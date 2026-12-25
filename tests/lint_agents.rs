//! `scripts/lint-agents.sh` (#1053): each AGENTS.md rule has a diff that trips it and one that
//! passes.

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
}

/// Lints `after` against `before` (both `(path, text)` lists) and returns (passed, output).
fn lint(before: &[(&str, &str)], after: &[(&str, &str)]) -> (bool, String) {
    lint_on(before, after, None)
}

/// `lint` in CI, where `event` is the file of the run's event.
fn lint_on(before: &[(&str, &str)], after: &[(&str, &str)], event: Option<&str>) -> (bool, String) {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "-b", "main"]);
    for (round, files) in [before, after].into_iter().enumerate() {
        for (p, text) in files {
            let p = d.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        git(d, &["add", "-A"]);
        git(
            d,
            &["commit", "-q", "--allow-empty", "-m", &round.to_string()],
        );
        if round == 0 {
            git(d, &["branch", "base"]);
        }
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/lint-agents.sh");
    let mut script = Command::new(script);
    script
        .current_dir(d)
        .env("AGENTS_LINT_BASE", "base")
        .env_remove("GITHUB_EVENT_PATH")
        .env_remove("GIT_DIR");
    let file = tempfile::NamedTempFile::new().unwrap();
    if let Some(event) = event {
        std::fs::write(file.path(), event).unwrap();
        script.env("GITHUB_EVENT_PATH", file.path());
    }
    let out = script.output().unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), said)
}

const EVENT: &str = "#[derive(Serialize, Deserialize)]\n#[serde(deny_unknown_fields)]\npub struct AgentUp {\n    pub name: String,\n";
const KNOWN: &str =
    "pub enum Known {\n    #[serde(rename = \"agent.up\")]\n    AgentUp(AgentUp),\n";

fn event(fields: &str) -> String {
    format!("{EVENT}{fields}}}\n")
}

#[test]
fn a_new_event_field_must_default_and_skip_when_unset() {
    let before = event("");
    let ev = |f: &str| lint(&[("src/event.rs", &before)], &[("src/event.rs", &event(f))]);
    let (ok, said) = ev("    pub host: String,\n");
    assert!(!ok && said.contains("src/event.rs:5: wire"), "{said}");
    let (ok, said) = ev(
        "    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub host: Option<String>,\n",
    );
    assert!(ok, "{said}");
    let (ok, said) = ev(
        "    #[serde(default, skip_serializing_if = \"std::ops::Not::not\")]\n    pub flag: bool,\n",
    );
    assert!(ok, "any type is wire-safe with both: {said}");
    let (ok, _) = ev("    #[serde(default)]\n    pub flag: bool,\n");
    assert!(
        !ok,
        "default alone still writes the field for an old reader"
    );
    let (ok, said) = ev("    // lint-allow(wire): a rollout PR\n    pub host: String,\n");
    assert!(ok, "{said}");
    let (ok, _) = ev("    // lint-allow(wire):\n    pub host: String,\n");
    assert!(!ok, "a marker names its reason");
}

#[test]
fn a_new_struct_is_not_a_new_field_and_old_code_is_not_flagged() {
    let old = event("    pub old: String,\n");
    let new = format!("{old}\n#[derive(Deserialize)]\npub struct Fresh {{\n    pub x: u8,\n}}\n");
    let (ok, said) = lint(&[("src/event.rs", &old)], &[("src/event.rs", &new)]);
    assert!(ok, "{said}");
}

#[test]
fn a_new_state_field_needs_serde_default() {
    let before = "#[derive(Serialize, Deserialize)]\npub struct State {\n    pub a: u8,\n}\n";
    let st = |f: &str| {
        let after = before.replace("}\n", &format!("{f}}}\n"));
        lint(&[("src/state.rs", before)], &[("src/state.rs", &after)])
    };
    assert!(!st("    pub b: u8,\n").0);
    assert!(st("    #[serde(default)]\n    pub b: u8,\n").0);
}

#[test]
fn a_new_config_key_needs_a_protocol_note() {
    let before = "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\npub struct Merge {\n    pub gate: String,\n}\n";
    let after = before.replace("}\n", "    pub up_to_date: bool,\n}\n");
    let proto = "# Protocol\n";
    let (ok, said) = lint(
        &[("src/setup.rs", before), ("docs/PROTOCOL.md", proto)],
        &[("src/setup.rs", &after), ("docs/PROTOCOL.md", proto)],
    );
    assert!(!ok && said.contains("up_to_date"), "{said}");
    let noted = format!("{proto}`up_to_date` ships in two PRs.\n");
    let (ok, said) = lint(
        &[("src/setup.rs", before), ("docs/PROTOCOL.md", proto)],
        &[("src/setup.rs", &after), ("docs/PROTOCOL.md", &noted)],
    );
    assert!(ok, "{said}");
}

#[test]
fn a_new_known_variant_needs_its_protocol_row() {
    let before = format!("{KNOWN}}}\n");
    let after =
        format!("{KNOWN}    #[serde(rename = \"agent.new\")]\n    AgentNew(AgentNew),\n}}\n");
    let (ok, said) = lint(
        &[
            ("src/event.rs", &before),
            ("docs/PROTOCOL.md", "| `agent.up` |\n"),
        ],
        &[
            ("src/event.rs", &after),
            ("docs/PROTOCOL.md", "| `agent.up` |\n"),
        ],
    );
    assert!(!ok && said.contains("agent.new"), "{said}");
    let docs = "| `agent.up` |\n| `agent.new` |\n";
    let (ok, said) = lint(
        &[
            ("src/event.rs", &before),
            ("docs/PROTOCOL.md", "| `agent.up` |\n"),
        ],
        &[("src/event.rs", &after), ("docs/PROTOCOL.md", docs)],
    );
    assert!(ok, "{said}");
}

#[test]
fn a_new_signal_or_delete_site_belongs_to_a_proof_owner() {
    let before = "fn f() {}\n";
    let call = "fn f() {}\nfn g() { std::fs::remove_dir_all(p).ok(); }\n";
    let lintf = |path: &str, text: &str| lint(&[(path, before)], &[(path, text)]);
    let (ok, said) = lintf("src/merge.rs", call);
    assert!(!ok && said.contains("src/merge.rs:2: proof"), "{said}");
    assert!(lintf("src/retire.rs", call).0, "an owner may");
    let marked = "fn f() {}\n// lint-allow(proof): a scratch dir of its own\nfn g() { std::fs::remove_dir_all(p).ok(); }\n";
    assert!(lintf("src/merge.rs", marked).0);
    let in_tests = "fn f() {}\n#[cfg(test)]\nmod tests {\n    fn g() { std::fs::remove_dir_all(p).ok(); }\n}\n";
    assert!(
        lintf("src/merge.rs", in_tests).0,
        "tests clean up after themselves"
    );
}

#[test]
fn a_change_of_the_macos_file_needs_the_label_mac() {
    let mac = "src/platform/macos.rs";
    let before = [(mac, "fn a() {}\n")];
    let after = [(mac, "fn b() {}\n")];
    let pr = |labels: &str| {
        // A body that quotes a label is no label.
        format!(
            "{{\"pull_request\": {{\"body\": \"\\\"name\\\": \\\"mac\\\"\", \"labels\": [{labels}]}}}}"
        )
    };
    let with = pr(r#"{"id": 1, "name": "mac"}"#);
    let (ok, said) = lint_on(&before, &after, Some(&with));
    assert!(ok, "{said}");
    for without in [pr(""), pr(r#"{"name": "mac-mini"}"#)] {
        let (ok, said) = lint_on(&before, &after, Some(&without));
        assert!(!ok && said.contains("add the label mac"), "{said}");
    }
    // By hand there is no event: said, not failed.
    let (ok, said) = lint(&before, &after);
    assert!(ok && said.contains("needs the label mac"), "{said}");
    let other = [("src/platform/linux.rs", "fn a() {}\n")];
    let (ok, said) = lint_on(&before, &[(before[0]), other[0]], Some(&pr("")));
    assert!(ok && said.is_empty(), "another file: {said}");
}
