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
            "concurrency:\n  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.sha }}\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}"
        ),
        "superseded runs must not keep competing for macOS runners"
    );
    let macos = macos_job(&text);
    assert!(
        macos.contains(
            "    concurrency:\n      group: build-macos-${{ github.event.pull_request.number || github.ref }}\n      cancel-in-progress: false\n"
        ),
        "main's macOS jobs run one at a time, and a running one finishes"
    );
    let runner = macos
        .lines()
        .find_map(|l| l.trim().strip_prefix("runs-on:"))
        .map(str::trim)
        .expect("build-macos runs-on");
    // Intel is the way back when ARM runners cannot be had (#588): one line.
    assert!(["macos-26", "macos-26-intel"].contains(&runner), "{runner}");
    let (top, _) = text.split_once("\njobs:\n").expect("jobs");
    for profile in ["DEV", "TEST"] {
        assert!(
            top.contains(&format!("  CARGO_PROFILE_{profile}_DEBUG: \"0\"\n")),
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
            .any(|line| line == "    timeout-minutes: 34"),
        "the macOS job itself is bounded so an unlisted step cannot hold a scarce runner"
    );
    assert!(
        !macos
            .lines()
            .any(|line| line.trim().starts_with("run: cargo build")),
        "cargo test already builds the crate; a separate build wastes scarce macOS runner time"
    );
    // About 1.4x the Intel times without a cache measured in #1519; together they fit the job's 34.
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
    assert!(
        linux.contains("        RUST_TEST_THREADS: \"32\"\n"),
        "the tests mostly wait: one a core takes three times as long"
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
    let needs = [
        "clippy",
        "test",
        "build-macos",
        "web",
        "host-install",
        "binary",
        "binary-macos",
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
    assert_eq!(
        text.matches(": write").count(),
        publish.matches(": write").count(),
        "another job may write"
    );
    let code = |job: &str| -> String {
        let lines = job.lines().filter(|l| !l.trim_start().starts_with('#'));
        lines.collect::<Vec<_>>().join("\n")
    };
    let binaries = [job(&text, "binary"), job(&text, "binary-macos")];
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
    // The macOS one only for a commit whose macOS tests passed. A skipped or replaced
    // `build-macos` skips it, and `publish` asks for both programs.
    for line in [
        "    needs: build-macos\n",
        "    if: ${{ !cancelled() && github.event_name == 'push' && needs.build-macos.result == 'success' }}\n",
    ] {
        assert!(binaries[1].contains(line), "{line}");
    }
    for own in ["checkout", "cargo", "rustup"] {
        assert!(
            !code(publish).contains(own),
            "the job that can write must run no code of the crate: {own}"
        );
    }
    assert!(!text.contains("write-all"));
    // A moved tag must not reach a binary the machines run.
    for j in [binaries[0], binaries[1], publish] {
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
        if step[0].contains("actions/rust-cache") {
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
    assert_eq!(text.matches("runs-on: macos").count(), 2);
    // The arm64 binary takes the second place, on a push only and after the first.
    assert!(job(&text, "binary-macos").contains("    needs: build-macos\n"));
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
    macos_needed_in(Path::new(env!("CARGO_MANIFEST_DIR")), paths)
}

/// The script run from `root` as the checkout.
fn macos_needed_in(root: &Path, paths: &[&str]) -> String {
    let mut child =
        Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/ci-macos-needed.sh"))
            .current_dir(root)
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

/// A checkout with two commits, so that the script has a diff to read.
struct Checkout(tempfile::TempDir);

impl Checkout {
    /// `None` is a file that is not there on that side.
    fn new(files: &[(&str, Option<&str>, Option<&str>)]) -> Self {
        let checkout = Checkout(tempfile::tempdir().unwrap());
        checkout.git(&["init", "-q"]);
        checkout.commit(files.iter().map(|(path, old, _)| (*path, *old)));
        checkout.commit(files.iter().map(|(path, _, new)| (*path, *new)));
        checkout
    }

    fn commit<'a>(&self, files: impl Iterator<Item = (&'a str, Option<&'a str>)>) {
        for (path, text) in files {
            let path = self.0.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            match text {
                Some(text) => std::fs::write(path, text).unwrap(),
                None => drop(std::fs::remove_file(path)),
            }
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "c"]);
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(self.0.path())
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    fn needed(&self, paths: &[&str]) -> String {
        macos_needed_in(self.0.path(), paths)
    }
}

/// What the script says of a PR that turns `src/new.rs` from `old` into `new`.
fn changed(old: &str, new: &str) -> String {
    Checkout::new(&[("src/new.rs", Some(old), Some(new))]).needed(&["src/new.rs"])
}

#[test]
fn a_pr_takes_the_macos_build_only_for_code_that_deletes_stops_or_updates() {
    let after_merge = [
        "README.md",
        "Cargo.lock",
        "web/src/findings.ts",
        "a/new/thing",
    ];
    assert_eq!(macos_needed(&after_merge), "false");
    for path in [
        "src/kill.rs",
        "src/kill/groups.rs",
        "src/mux/tmux.rs",
        "src/scan/stop.rs",
        "src/worktree.rs",
        "src/update.rs",
        "src/merge.rs",
        "src/host/disk.rs",
        "src/cli/teardown.rs",
        ".github/workflows/rust.yml",
        "scripts/ci-macos-needed.sh",
        "scripts/ci-macos-lines.py",
    ] {
        assert_eq!(macos_needed(&["README.md", path]), "true", "{path}");
    }
    assert_eq!(macos_needed(&[]), "true", "an empty diff proves nothing");
}

/// The lines of `text` that delete or signal, outside its test modules.
fn deletes_or_signals(text: &str) -> usize {
    let mut lines = text.lines().peekable();
    let mut found = 0;
    while let Some(line) = lines.next() {
        let module = |l: &&str| l.starts_with("mod ") || l.starts_with("pub(crate) mod ");
        if line.ends_with("#[cfg(test)]") && lines.peek().is_some_and(module) {
            // `mod x;` is that line; `mod x {` ends at the `}` in column 0.
            if lines.next().is_some_and(|m| m.ends_with('{')) {
                lines.by_ref().find(|l| l.starts_with('}'));
            }
            continue;
        }
        let calls = [
            "remove_dir",
            "remove_file",
            "libc::kill",
            "killpg",
            ".kill()",
            "start_kill",
            "\"worktree\", \"remove\"",
        ];
        if !line.trim_start().starts_with("//") && calls.iter().any(|c| line.contains(c)) {
            found += 1;
        }
    }
    found
}

/// Every file with code outside tests: a `tests.rs` or a `tests` folder is a test module.
fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.ends_with("tests") {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

/// Whatever file of src/ deletes or signals takes the macOS build when such a line is new:
/// listed by name, or found by the script's own read of it. The reader also reads every file.
#[test]
fn every_file_that_deletes_or_signals_takes_the_macos_build() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    let parse = "import runpy, sys
source = runpy.run_path(sys.argv[1])['Source']
for path in sys.argv[2:]:
    try: source(open(path, encoding='utf-8').read())
    except Exception as error: sys.exit(f'{path}: {error}')";
    let status = Command::new("python3")
        .args(["-I", "-c", parse])
        .arg(root.join("scripts/ci-macos-lines.py"))
        .args(&files)
        .status()
        .unwrap();
    assert!(status.success());
    let texts: Vec<(String, String)> = files
        .iter()
        .map(|file| {
            let path = file.strip_prefix(root).unwrap().to_str().unwrap();
            (path.to_string(), std::fs::read_to_string(file).unwrap())
        })
        .filter(|(_, text)| deletes_or_signals(text) > 0)
        .collect();
    assert!(texts.len() > 10, "found only {} such files", texts.len());
    let added: Vec<_> = texts
        .iter()
        .map(|(path, text)| (path.as_str(), None, Some(text.as_str())))
        .collect();
    let checkout = Checkout::new(&added);
    for (path, _) in &texts {
        assert_eq!(checkout.needed(&[path]), "true", "{path}");
    }
}

/// A file that deletes, with a function that does not.
const MIXED: &str = r#"fn drop_tree(p: &Path, clean: bool) {
    if !clean {
        return;
    }
    let _ = std::fs::remove_dir_all(p);
}

fn label() -> &'static str {
    "idle }"
}
"#;

#[test]
fn a_change_beside_a_delete_skips_the_macos_build() {
    assert_eq!(changed(MIXED, &MIXED.replace("idle", "busy")), "false");
    let braces = MIXED.replace("\"idle }\"", "['{', '\\'', r#\"}\"#].len() // {\n");
    assert_eq!(changed(MIXED, &braces), "false");
}

#[test]
fn a_change_in_a_function_that_deletes_or_signals_takes_the_macos_build() {
    // The condition before the call decides, and the call itself is not in the diff.
    assert_eq!(changed(MIXED, &MIXED.replace("!clean", "clean")), "true");
    // A delete commented out leaves no removed line.
    let off = MIXED
        .replace("    let _ =", "    /*\n    let _ =")
        .replace("(p);\n", "(p);\n    */\n");
    assert_eq!(changed(MIXED, &off), "true");
    // A guard that goes is a change too.
    let unguarded = MIXED.replace("    if !clean {\n        return;\n    }\n", "");
    assert_eq!(changed(MIXED, &unguarded), "true");
    for call in [
        "std::fs::remove_dir_all(p)",
        "std::fs::remove_file(p)",
        "libc::kill(pid, 0)",
        "libc::killpg(pid, 0)",
        "child.kill()",
        "child.start_kill()",
        "git(&[\"worktree\", \"remove\", p])",
        "git(&[\n        \"worktree\",\n        \"remove\",\n    ])",
    ] {
        let with = |n: u8| format!("fn f() {{\n    let n = {n};\n    {call};\n}}\n");
        assert_eq!(changed(&with(1), &with(2)), "true", "{call}");
        // The call that goes, and the whole function that goes.
        let without = "fn f() {\n    let n = 1;\n}\n";
        assert_eq!(changed(&with(1), without), "true", "{call}");
        assert_eq!(changed(&with(1), "fn g() {}\n"), "true", "{call}");
    }
}

#[test]
fn a_change_in_code_only_macos_compiles_takes_the_macos_build() {
    for cfg in [
        "#[cfg(target_os = \"macos\")]",
        "#[cfg(not(target_os = \"linux\"))]",
        "#[cfg(any(target_vendor = \"apple\", test))]",
    ] {
        // A function, a block in one, a module, a field, a match arm and one statement.
        for text in [
            format!("{cfg}\nfn f<A, B>(a: A, b: B) -> u8 {{\n    1\n}}\n"),
            format!("fn f() {{\n    {cfg}\n    {{\n        g(1);\n    }}\n}}\n"),
            format!("{cfg}\nmod imp {{\n    pub fn f() -> u8 {{\n        1\n    }}\n}}\n"),
            "mod imp {\n    #![cfg(target_os = \"macos\")]\n    const N: u8 = 1;\n}\n".to_string(),
            format!("struct S {{\n    {cfg}\n    n: [u8; 1],\n}}\n"),
            format!(
                "fn f(n: u8) -> u8 {{\n    match n {{\n        {cfg}\n        0 => 1,\n        _ => 2,\n    }}\n}}\n"
            ),
            format!("fn f() {{\n    {cfg}\n    let n: HashMap<u8, u8> =\n        g(1);\n}}\n"),
        ] {
            let new = text.replace('1', "3");
            assert_ne!(new, text);
            assert_eq!(changed(&text, &new), "true", "{text}");
        }
        // The `cfg` itself, added or dropped.
        let plain = "fn f() {}\n";
        let gated = format!("{cfg}\n{plain}");
        assert_eq!(changed(plain, &gated), "true", "{cfg}");
        assert_eq!(changed(&gated, plain), "true", "{cfg}");
    }
    // The `cfg` covers its own item and no more, and a `cfg!` branch compiles everywhere.
    let text = "#[cfg(target_os = \"macos\")]\nfn a() {}\nfn b() -> bool {\n    cfg!(target_os = \"macos\")\n}\n";
    assert_eq!(changed(text, &text.replace("bool {", "bool  {")), "false");
}

#[test]
fn comments_and_test_modules_do_not_count() {
    let old = "#[cfg(test)]\nmod tests {\n    fn f() {\n        child.kill();\n    }\n}\n";
    let new = old.replace("child.kill();", "child.start_kill();");
    assert_eq!(changed(old, &format!("// remove_file\n{new}")), "false");
    // Another platform's code in a test module runs on a PR's Linux job or on main.
    let test_file = |n: u8| format!("fn f() {{\n    child.kill();\n    g({n});\n}}\n");
    let checkout = Checkout::new(&[("tests/new.rs", Some(&test_file(1)), Some(&test_file(2)))]);
    assert_eq!(checkout.needed(&["tests/new.rs"]), "false");
    // What follows a test module is product code again, whichever way the module is written.
    for module in ["mod tests;\n", "mod tests {\n    fn f() {}\n}\n"] {
        let with = |n: u8| {
            format!("#[cfg(test)]\n{module}fn f() {{\n    child.kill();\n    g({n});\n}}\n")
        };
        assert_eq!(changed(&with(1), &with(2)), "true", "{module}");
        assert_eq!(deletes_or_signals(&with(1)), 1, "{module}");
    }
}

#[test]
fn what_the_script_cannot_read_takes_the_macos_build() {
    let harmless = "fn f() {}\n";
    for broken in [
        "fn f() {\n",
        "fn f() {}}\n",
        "fn f() { \"\n }\n",
        "/* fn f() {}\n",
    ] {
        assert_eq!(changed(harmless, broken), "true", "{broken:?}");
        assert_eq!(changed(broken, harmless), "true", "{broken:?}");
    }
    let deleted = Checkout::new(&[("src/new.rs", Some(harmless), None)]);
    assert_eq!(deleted.needed(&["src/new.rs"]), "true");
    let renamed = Checkout::new(&[
        ("src/old.rs", Some(harmless), None),
        ("src/new.rs", None, Some(harmless)),
    ]);
    assert_eq!(renamed.needed(&["src/old.rs", "src/new.rs"]), "true");
    let same = Checkout::new(&[("src/new.rs", Some(harmless), Some(harmless))]);
    assert_eq!(same.needed(&["src/new.rs"]), "true", "an empty diff");
    assert_eq!(same.needed(&["src/gone.rs"]), "true", "no such file");
    let bare = tempfile::tempdir().unwrap();
    assert_eq!(
        macos_needed_in(bare.path(), &["src/new.rs"]),
        "true",
        "no diff"
    );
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
        "cargo test --no-fail-fast --test '*' >\"$log\" 2>&1 &\n",
        "cargo test --no-fail-fast --bins || failed=1\n",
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
    let main = "github.event_name == 'push' && github.ref == 'refs/heads/main'";
    let other = "github.event_name != 'push' || github.ref != 'refs/heads/main'";
    let all: Vec<&str> = action.split("\n  - ").skip(1).collect();
    assert_eq!(all.len(), 4);
    // The toolchain downloads beside the restore, and is waited for even when that failed.
    assert!(
        all[0].contains("rustup toolchain install || true; touch \"$RUNNER_TEMP/rustup.done\""),
        "{}",
        all[0]
    );
    assert!(
        all[3].starts_with("if: always()\n")
            && all[3].contains("while [ ! -e \"$RUNNER_TEMP/rustup.done\" ]"),
        "{}",
        all[3]
    );
    let steps = &all[1..3];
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
}

/// #1563: `web` is a sum as `build` is, of the shards and the job that tests against the hub.
#[test]
fn web_passes_only_when_every_part_succeeded() {
    let text = workflow();
    let web = job(&text, "web");
    for line in [
        "    needs: [web-shard, host-install]\n",
        "    if: always()\n",
        "        RESULTS: ${{ join(needs.*.result, ' ') }}\n",
        "        [ \"$RESULTS\" = \"success success\" ]\n",
    ] {
        assert!(web.contains(line), "{line}");
    }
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
fn publish_skips_a_commit_its_token_may_not_tag_and_fails_on_any_other_refusal() {
    assert_eq!(publish_step("a", "a", 0), (0, "create\n".into()));
    // main has other workflow files: nothing is asked of GitHub.
    assert_eq!(publish_step("a", "b", 0), (0, String::new()));
    // Refused though the files match: a real failure.
    assert_eq!(publish_step("a", "a", 1), (1, "create\n".into()));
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
}

/// The install script with an `npx` that runs `body`, where `$n` is the try. Returns the exit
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
    let npx = format!(
        "#!/bin/sh\necho x >>'{0}/tries'\nn=$(wc -l <'{0}/tries')\n{body}\n",
        dir.display()
    );
    // A child writes it: a descriptor held here would be shared by another test's fork.
    let written = Command::new("sh")
        .args([
            "-c",
            "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"",
            "sh",
            &npx,
        ])
        .arg(dir.join("npx"))
        .status()
        .unwrap();
    assert!(written.success());
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let status = Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/playwright-install.sh"))
        .args(args)
        .env("PATH", path)
        .env("PLAYWRIGHT_TRY_SECONDS", "2")
        .stdout(Stdio::null())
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
    let chromium = r#"[ "$*" = "playwright install --only-shell chromium" ]"#;
    assert_eq!(browser_install(chromium), (0, "1".into()));
    let webkit = r#"[ "$*" = "playwright install --with-deps webkit" ]"#;
    let args = ["--with-deps", "webkit"];
    assert_eq!(browser_install_of(&args, webkit), (0, "1".into()));
}
