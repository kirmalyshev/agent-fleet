//! The release (#2003): `release.yml` picks the commit, `scripts/release-start.sh` starts
//! `release-build.yml` on a branch at it, which publishes, and `homebrew.yml` follows.

use std::path::Path;
use std::process::Command;

fn read(file: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap()
}

fn workflow(name: &str) -> String {
    read(&format!(".github/workflows/{name}.yml"))
}

fn job<'a>(text: &'a str, name: &str) -> &'a str {
    let (_, rest) = text
        .split_once(&format!("\n  {name}:\n"))
        .unwrap_or_else(|| panic!("{name} job"));
    let end = rest
        .match_indices("\n  ")
        .find(|(i, _)| rest[i + 3..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '#'))
        .map_or(rest.len(), |(i, _)| i);
    &rest[..end]
}

/// The script of the step `name` of a job, run by the step's `bash -e` in an empty folder that
/// holds `files`, with `gh` as told. Returns the exit code, what it wrote (stderr, then stdout),
/// and the step's outputs and summary.
fn step(
    job: &str,
    name: &str,
    gh: &str,
    env: &[(&str, &str)],
    files: &[&str],
) -> (i32, String, String) {
    let (_, step) = job
        .split_once(&format!("name: {name}\n"))
        .expect("the step");
    let (_, run) = step.split_once("      run: |\n").expect("its script");
    let script: String = run
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("        "))
        .map(|l| format!("{}\n", l.get(8..).unwrap_or_default()))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    for file in files {
        std::fs::write(dir.path().join(file), "program").unwrap();
    }
    let said = dir.path().join("said");
    let out = Command::new("bash")
        .args(["-eo", "pipefail", "-c", &format!("{gh}\n{script}")])
        .current_dir(dir.path())
        .env("GITHUB_SHA", "abc")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_OUTPUT", &said)
        .env("GITHUB_STEP_SUMMARY", &said)
        .envs(env.iter().copied())
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&[out.stderr, out.stdout].concat()).into_owned(),
        std::fs::read_to_string(said).unwrap_or_default(),
    )
}

#[test]
fn a_release_is_started_by_hand_and_on_main_only() {
    let text = workflow("release");
    // No other trigger, and no input but the one optional `commit` (#2785): all of `on:`, up to
    // the next key at the margin.
    let (_, on) = text.split_once("\non:\n").unwrap();
    let keys: Vec<&str> = on
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with([' ', '#']))
        .filter(|l| {
            let said = l.trim_start();
            !said.is_empty() && !said.starts_with('#') && !said.starts_with("description:")
        })
        .collect();
    let only = [
        "  workflow_dispatch:",
        "    inputs:",
        "      commit:",
        "        required: false",
        "        type: string",
    ];
    assert_eq!(keys, only);
    let pick = job(&text, "pick");
    // Typed by a person: it reaches the script as data, through `env`, never pasted into it.
    let uses: Vec<&str> = text.lines().filter(|l| l.contains("inputs.")).collect();
    assert_eq!(uses, ["        COMMIT: ${{ inputs.commit }}"]);
    let (_, plan) = pick.split_once("name: What the release is\n").unwrap();
    let (env, script) = plan.split_once("      run: |\n").unwrap();
    assert!(env.contains("\n        COMMIT: ${{ inputs.commit }}\n"));
    let script = script.split("\n    - ").next().unwrap();
    assert!(script.contains("${COMMIT:+--commit \"$COMMIT\"}") && !script.contains("${{"));
    let main = |r: &str| step(pick, "Started on main only", "", &[("GITHUB_REF", r)], &[]).0;
    assert_eq!(main("refs/heads/main"), 0);
    assert_eq!(main("refs/heads/x"), 1);
    assert_eq!(main("refs/tags/0.1.2"), 1);
    // What the plan is asked for: the commit, as one argument, only when one was typed.
    let asked = |commit: &str| {
        let (code, said, _) = step(
            pick,
            "What the release is",
            "cargo() { printf '[%s]' \"$@\" >&2; echo commit=abc; }",
            &[("COMMIT", commit)],
            &[],
        );
        assert_eq!(code, 0, "{said}");
        said
    };
    let plain = "[run][--locked][--][release][--plan]";
    let notes = "[--notes][notes.md]";
    assert!(asked("").contains(&format!("{plain}{notes}")));
    assert!(asked("a b;c").contains(&format!("{plain}[--commit][a b;c]{notes}")));
    // Every other job of it comes after `pick`.
    assert!(job(&text, "start").contains("    needs: [pick]\n"));
    // The build takes a candidate branch at a commit of main, and nothing else.
    let guard = job(&workflow("release-build"), "guard").to_string();
    let check = |r: &str, status: &str| {
        let (code, _, out) = step(
            &guard,
            "A candidate branch, at a commit of main",
            "gh() { echo \"$STATUS\"; }",
            &[("GITHUB_REF", r), ("STATUS", status)],
            &[],
        );
        (code, out)
    };
    let candidate = "refs/heads/release-candidate/0.1.2";
    assert_eq!(check(candidate, "behind"), (0, "version=0.1.2\n".into()));
    assert_eq!(check(candidate, "identical").0, 0);
    assert_eq!(check(candidate, "diverged").0, 1);
    assert_eq!(check("refs/heads/main", "identical").0, 1);
    assert_eq!(check("refs/heads/release-candidate/x", "identical").0, 1);
}

/// `scripts/release-start.sh` with a `gh` that has `old` as a candidate branch of `age`, with
/// `going` runs under way. `dispatch`: `url` prints the run's address and lists no run, `listed`
/// prints none and lists it, `lost` neither, `no` fails. Returns the exit code and the calls that
/// change something.
fn start(old: &str, going: &str, age: &str, dispatch: &str) -> (i32, String) {
    let dir = tempfile::tempdir().unwrap();
    let calls = dir.path().join("calls");
    let gh = r#"gh() {
      case "$*" in
        *matching-refs*) [ -z "$OLD" ] || echo "refs/heads/$OLD" ;;
        "api repos/o/r/activity"*) echo "$AGE" ;;
        "run list"*'!= "completed"'*) echo "$GOING" ;;
        "run list"*) [ -f "$CALLS.run" ] && echo 1 || echo 0 ;;
        "run view 9 "*) : ;;
        "workflow run"*)
          echo "$*" >>"$CALLS"
          case $DISPATCH in
            url) echo https://github.com/o/r/actions/runs/9 ;;
            listed) : >"$CALLS.run" ;;
            lost) ;;
            *) return 1 ;;
          esac ;;
        *) echo "$*" >>"$CALLS" ;;
      esac
    }"#;
    let out = Command::new("sh")
        .args(["-c", &format!("{gh}\n{}", read("scripts/release-start.sh"))])
        .env("CALLS", &calls)
        .env("OLD", old)
        .env("GOING", going)
        .env("AGE", age)
        .env("DISPATCH", dispatch)
        .env("GH_REPO", "o/r")
        .env("COMMIT", "abc")
        .env("VERSION", "0.1.2")
        .env("GITHUB_RUN_ID", "7")
        .env("GITHUB_STEP_SUMMARY", dir.path().join("summary"))
        .env("WAIT", "0")
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        std::fs::read_to_string(calls).unwrap_or_default(),
    )
}

#[test]
fn a_start_makes_the_branch_and_two_builds_never_meet() {
    let make = "api repos/o/r/git/refs -f ref=refs/heads/release-candidate/0.1.2 -f sha=abc\n\
                workflow run release-build.yml --ref release-candidate/0.1.2 -f notes_run=7\n";
    let delete = "api -X DELETE repos/o/r/git/refs/heads/release-candidate/0.1.2\n";
    let old = "release-candidate/0.1.2";
    // The run's number is printed, and the list of runs never has it.
    assert_eq!(start("", "0", "", "url"), (0, make.into()));
    assert_eq!(start("", "0", "", "listed"), (0, make.into()));
    // No number and no run listed: the branch stays, for a build was started.
    assert_eq!(start("", "0", "", "lost"), (1, make.into()));
    // Not dispatched: the branch does not stay.
    assert_eq!(start("", "0", "", "no"), (1, format!("{make}{delete}")));
    // A build under way, a young branch with none listed, one of unknown age: nothing changes.
    for (going, age) in [("1", "old"), ("0", "young"), ("0", "unknown")] {
        assert_eq!(start(old, going, age, "url"), (1, String::new()), "{age}");
    }
    // A branch an ended build could not delete goes first.
    assert_eq!(
        start(old, "0", "old", "url"),
        (0, format!("{delete}{make}"))
    );
}

/// `scripts/ci-downloads.sh` where the first `fail` fetches fail. Returns the exit code and how
/// often it fetched.
fn downloads(fail: u32) -> (i32, usize) {
    let dir = tempfile::tempdir().unwrap();
    let calls = dir.path().join("calls");
    let stand_ins = r#"rustup() { :; }
    cargo() { echo . >>"$CALLS"; [ "$(wc -l <"$CALLS")" -gt "$FAIL" ]; }"#;
    let script = read("scripts/ci-downloads.sh");
    let out = Command::new("sh")
        .args(["-c", &format!("{stand_ins}\n{script}"), "sh", "a-target"])
        .env("CALLS", &calls)
        .env("FAIL", fail.to_string())
        .env("WAIT", "0")
        .output()
        .unwrap();
    let fetched = std::fs::read_to_string(calls).unwrap().lines().count();
    (out.status.code().unwrap(), fetched)
}

#[test]
fn a_release_builds_downloads_are_tried_three_times() {
    assert_eq!(downloads(0), (0, 1));
    assert_eq!(downloads(2), (0, 3));
    assert_eq!(downloads(3), (1, 3));
}

#[test]
fn only_what_started_on_both_systems_is_published_under_the_commit_it_names() {
    let text = workflow("release-build");
    let publish = job(&text, "publish");
    for need in ["guard", "linux", "mac-started"] {
        assert!(
            publish.contains(&format!("needs.{need}.result == 'success'")),
            "{need}"
        );
    }
    let verify = publish
        .find("name: The attestation names this commit\n")
        .expect("verify");
    assert!(verify < publish.find("gh release create").expect("create"));
    assert!(publish.contains("--source-digest \"$GITHUB_SHA\""));
    let gh = r#"gh() {
      case "$1 $2" in
        "release view") [ -n "$STATE" ] && echo "$STATE" ;;
        "release list") printf '%s\n' build-x v0.1.1 $RELEASED ;;
        *) echo "$*" >&2 ;;
      esac
    }"#;
    let run = |state: &str, released: &str| {
        let env = [
            ("STATE", state),
            ("RELEASED", released),
            ("VERSION", "0.1.2"),
        ];
        let (code, said, _) = step(publish, "Release", gh, &env, &["agent-fleet-x", "notes.md"]);
        (code, said)
    };
    let (code, made) = run("", "");
    assert_eq!(code, 0, "{made}");
    assert!(
        made.starts_with("release create 0.1.2 agent-fleet-x SHA256SUMS --target abc --latest "),
        "{made}"
    );
    // A rerun: out already. A draft of a cut-off upload: made anew.
    assert_eq!(run("false abc", "0.1.2"), (0, String::new()));
    let (code, again) = run("true abc", "");
    assert!(
        code == 0 && again.starts_with("release delete 0.1.2 --yes\nrelease create "),
        "{again}"
    );
    // The number is taken, by another commit or by a later release.
    for (state, released) in [("false other", "0.1.2"), ("", "0.1.10")] {
        let (code, said) = run(state, released);
        assert!(code == 1 && said.contains("released already"), "{said}");
    }
}

#[test]
fn a_refusal_after_mains_workflow_files_moved_is_said_in_a_sentence() {
    let text = workflow("release-build");
    let publish = job(&text, "publish");
    // GitHub is asked first: it takes some such commits (#2103).
    let gh = r#"gh() {
      case "$1 $2" in
        "release view") return 1 ;;
        "release list") ;;
        "release create") return "$CREATE" ;;
        *ref=main) echo "$MAIN" ;;
        *) echo ours ;;
      esac
    }"#;
    let run = |create: &str, main: &str| {
        let env = [("CREATE", create), ("MAIN", main), ("VERSION", "0.1.2")];
        let files = ["agent-fleet-x", "notes.md"];
        let (code, _, summary) = step(publish, "Release", gh, &env, &files);
        (code, summary)
    };
    assert_eq!(run("0", "other"), (0, String::new()));
    let (code, said) = run("1", "other");
    assert_eq!(code, 1);
    assert!(
        said.contains("nothing was released. Pressing again is safe."),
        "{said}"
    );
    assert_eq!(
        run("1", "ours"),
        (1, String::new()),
        "another refusal says itself"
    );
}

#[test]
fn no_runner_is_said_as_no_runner_and_releases_nothing() {
    let text = workflow("release-build");
    let started = job(&text, "mac-started");
    let run = |first: (&str, &str), again: (&str, &str)| {
        let env = [
            ("FIRST_STARTED", first.0),
            ("FIRST", first.1),
            ("AGAIN_STARTED", again.0),
            ("AGAIN", again.1),
        ];
        let (code, _, summary) = step(started, "The Mac program started on a Mac", "", &env, &[]);
        (code, summary)
    };
    let lost = ("", "cancelled");
    assert_eq!(run(("true", "success"), ("", "skipped")).0, 0);
    assert_eq!(run(lost, ("true", "success")).0, 0);
    let (code, said) = run(lost, lost);
    assert!(
        code == 1 && said.contains("No Apple Silicon runner came"),
        "{said}"
    );
    assert!(said.contains("pressing again is safe"), "{said}");
    let (code, said) = run(("true", "failure"), ("", "skipped"));
    assert!(
        code == 1 && said.contains("did not start as this release"),
        "{said}"
    );
    assert!(job(&text, "mac-start").contains("runs-on: macos-15\n"));
}

#[test]
fn the_jobs_that_write_run_no_code_and_the_branch_goes_at_the_end() {
    for (file, writers) in [
        ("release", &["start"][..]),
        ("release-build", &["publish", "after", "cleanup"]),
    ] {
        let text = workflow(file);
        let allowed: usize = writers
            .iter()
            .map(|w| job(&text, w).matches(": write").count())
            .sum();
        assert_eq!(
            text.matches(": write").count(),
            allowed,
            "{file}: another job may write"
        );
        for w in writers {
            let lines = job(&text, w)
                .lines()
                .filter(|l| !l.trim_start().starts_with('#'));
            let code: String = lines.collect::<Vec<_>>().join("\n");
            assert!(!code.contains("cargo ") && !code.contains("rustup"), "{w}");
        }
    }
    let text = workflow("release-build");
    let cleanup = job(&text, "cleanup");
    assert!(cleanup.contains(
        "if: ${{ always() && startsWith(github.ref, 'refs/heads/release-candidate/') }}"
    ));
    for need in ["linux", "mac", "mac-start-again", "publish", "after"] {
        assert!(cleanup.contains(need), "waits for {need}");
    }
    // What a tag made by the workflow's token starts nothing of by itself.
    let after = job(&text, "after");
    for dispatch in [
        "homebrew.yml --ref \"$VERSION\"",
        "desktop.yml --ref \"$VERSION\"",
        "tmux-mac.yml --ref \"$VERSION\"",
    ] {
        assert!(after.contains(dispatch), "{dispatch}");
    }
}

#[test]
fn a_pushed_tag_releases_nothing_and_the_installers_carry_the_releases_number() {
    for name in ["rust", "desktop", "homebrew", "release", "release-build"] {
        assert!(!workflow(name).contains("\n    tags:"), "{name}");
    }
    let desktop = workflow("desktop");
    assert!(desktop.contains("\n  workflow_dispatch:\n"));
    assert_eq!(
        desktop.matches("tauri-apps/cli@2.13.1 build").count(),
        desktop.matches("${AGENT_FLEET_RELEASE:+--config ").count()
    );
    assert!(read("scripts/sign/fetch.sh").contains("--event workflow_dispatch"));
}

#[test]
fn the_taps_key_reaches_only_the_step_that_pushes_on_a_tag() {
    let text = workflow("homebrew");
    let homebrew = job(&text, "homebrew");
    assert!(homebrew.contains("if: startsWith(github.ref, 'refs/tags/') && !inputs.version"));
    // `current`, which the proof waits for: the address the formula script writes.
    assert!(homebrew.contains("/releases/download/$version/"));
    assert!(homebrew.contains("\n    environment: homebrew-tap\n"));
    let (before, push) = homebrew
        .split_once("    - name: Push it to the tap\n")
        .expect("the step");
    assert!(push.contains("KEY: ${{ secrets.HOMEBREW_TAP_DEPLOY_KEY }}"));
    assert!(push.contains("StrictHostKeyChecking=yes"));
    // The other steps learn only whether there is a key.
    assert!(!before.contains("${{ secrets.HOMEBREW_TAP_DEPLOY_KEY }}"));
    assert_eq!(
        text.matches("secrets.HOMEBREW_TAP_DEPLOY_KEY }}").count(),
        1
    );
}

/// A moved tag of an action must not reach a program the machines run.
#[test]
fn every_action_of_the_release_is_githubs_own_at_a_full_commit() {
    for file in ["release", "release-build", "mac-test", "homebrew"] {
        for uses in workflow(file)
            .lines()
            .filter_map(|l| l.split_once("uses: "))
            // A workflow of this repository is at the run's own commit.
            .filter(|(_, u)| !u.starts_with("./"))
        {
            let (name, rev) = uses.1.split_once('@').expect("a pinned action");
            let rev = rev.split(' ').next().unwrap();
            assert!(name.starts_with("actions/"), "{name}");
            assert!(
                rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
                "{file}: {name} at {rev}"
            );
        }
    }
}

/// No machine for the Mac's proof: the other Mac is asked, once. A proof that ran is not tried again.
#[test]
fn the_homebrew_proof_that_no_mac_took_is_tried_on_the_other_one() {
    let homebrew = workflow("homebrew");
    let (first, again) = (
        job(&homebrew, "homebrew-proof-mac"),
        job(&homebrew, "homebrew-proof-mac-again"),
    );
    assert!(first.contains("runs-on: macos-26\n"));
    assert!(again.contains("runs-on: macos-15\n"));
    assert!(again.contains("needs.homebrew-proof-mac.outputs.started != 'true'"));
    assert!(again.contains("needs.homebrew.outputs.current == 'true'"));
    let steps = |job: &str| {
        let (_, steps) = job.split_once("    steps:\n").expect("steps");
        let steps = steps.split("\n  #").next().unwrap();
        steps.trim_end().to_string()
    };
    assert_eq!(steps(first), steps(again));
}

/// The call comes from a run dispatched on the tag: the text read is `main`'s all the same (#2221).
#[test]
fn a_release_reads_start_md_of_main_against_its_program() {
    let homebrew = workflow("homebrew");
    let call = job(&homebrew, "start-commands");
    for line in [
        "if: ${{ !cancelled() && needs.homebrew.result == 'success' }}",
        "needs: [homebrew]",
        "uses: ./.github/workflows/start-commands.yml",
    ] {
        assert!(call.contains(line), "{line}");
    }
    assert!(
        workflow("start-commands")
            .contains("ref: ${{ github.event_name != 'pull_request' && 'main' || '' }}")
    );
}

/// A commit that `main`'s Mac jobs never reached is tested by the release, in one job what they
/// run in three (#2916).
#[test]
fn a_release_publishes_only_after_the_mac_tests_of_its_commit() {
    let (rust, mac) = (workflow("rust"), workflow("mac-test"));
    let (unit, rest) = (job(&rust, "mac-unit"), job(&rust, "mac-rest"));
    let more = job(&rust, "mac-unit-2");
    let ours = job(&mac, "test");
    let step = |text: &str, name: &str| {
        let (_, step) = text.split_once(&format!("- name: {name}\n")).expect(name);
        let step = step.split("\n    #").next().unwrap();
        step.split("\n    - ")
            .next()
            .unwrap()
            .trim_end()
            .to_string()
    };
    for (text, run) in [
        (unit, "run: cargo test --verbose --bins -- $MAC_UNIT_FIRST"),
        (
            more,
            "run: cargo test --verbose --bins -- $(printf -- '--skip %s ' $MAC_UNIT_FIRST)",
        ),
        (rest, "run: cargo test --verbose --test '*'"),
        (ours, "run: cargo test --verbose"),
    ] {
        assert!(step(text, "Run tests").ends_with(run), "{run}");
    }
    let install = "Host install refuses off Linux";
    assert_eq!(step(rest, install), step(ours, install));
    for part in [unit, more, rest, ours] {
        assert!(part.contains("runs-on: macos-26-intel\n"));
    }
    // The cache that `mac-rest` saves.
    assert!(ours.contains("        of: mac-rest\n"));
    let build = workflow("release-build");
    let publish = job(&build, "publish");
    assert!(publish.contains("needs.mac-tested.result == 'success'"));
    // `main`'s run makes no build of a commit whose Mac job was thrown out: the release does.
    let (release, mark) = publish
        .split_once("- name: The mark a Mac host takes it by\n")
        .expect("the mark, after the release");
    assert!(release.contains("- name: Release\n"));
    for part in [
        "continue-on-error: true\n",
        "gh release create \"$tag\" agent-fleet-*",
        "if [ \"$(draft)\" = false ]; then exit 0; fi",
        "GITHUB_STEP_SUMMARY",
    ] {
        assert!(mark.contains(part), "{part}");
    }
    assert!(job(&build, "mac-test-again").contains("mac-test.outputs.started != 'true'"));
}

/// Every job that builds a program to hand out builds the board page first, refuses the copy of it
/// kept in git, and asks the built program that it has not got that copy (#2006).
#[test]
fn every_job_that_ships_a_program_builds_the_board_page_first() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    let mut shipping = Vec::new();
    for file in std::fs::read_dir(dir).unwrap() {
        let path = file.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let (_, jobs) = text.split_once("\njobs:\n").unwrap_or_default();
        let names = jobs.lines().filter(|l| {
            l.starts_with("  ")
                && !l.starts_with("   ")
                && !l.starts_with("  #")
                && l.ends_with(':')
        });
        for name in names.map(|l| l.trim().trim_end_matches(':')) {
            let body = job(&text, name);
            let builds = ["cargo install --locked --path .", "cargo build --release"];
            let Some(at) = builds.iter().filter_map(|b| body.find(b)).min() else {
                continue;
            };
            let at_file = format!("{}: {name}", path.file_name().unwrap().to_string_lossy());
            assert!(
                body.contains("\n      AGENT_FLEET_PAGE: built\n"),
                "{at_file}"
            );
            assert!(
                ["scripts/build-page.sh", "bun run build"]
                    .iter()
                    .filter_map(|b| body.find(b))
                    .any(|page| page < at),
                "{at_file}"
            );
            let asked = body.find("scripts/check-page.sh ");
            assert!(asked.is_some_and(|ask| ask > at), "{at_file}");
            shipping.push(at_file);
        }
    }
    assert!(shipping.len() >= 6, "{shipping:?}");
}
