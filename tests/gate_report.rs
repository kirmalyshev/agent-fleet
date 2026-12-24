//! scripts/gate-report.sh: what a failed step of the merge gate says (#1760).

use std::process::Command;

fn report(log: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("step.log");
    std::fs::write(&file, log).unwrap();
    let out = Command::new("sh")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/gate-report.sh"
        ))
        .arg(&file)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_failed_test_is_named_first_then_the_start_of_each_message() {
    let compiling = "   Compiling x v0.1.0\n".repeat(500);
    let long: String = (1..=60).map(|i| format!("line {i}\n")).collect();
    let said = report(&format!(
        "{compiling}test a ... FAILED\nfailures:\n\n---- a stdout ----\n\
         thread 'a' panicked at tests/x.rs:216:\ndid not end\n\n\
         ---- m::b stdout ----\n{long}\nfailures:\n    a\n    m::b\n\n\
         test result: FAILED. 0 passed; 2 failed\n"
    ));
    assert!(
        said.starts_with("failed test: a\nfailed test: m::b\n"),
        "{said}"
    );
    assert!(
        said.contains("panicked at tests/x.rs:216:\ndid not end\n"),
        "{said}"
    );
    assert!(
        said.contains("line 40\n") && !said.contains("line 41\n"),
        "{said}"
    );
    assert!(!said.contains("Compiling"), "{said}");
}

#[test]
fn a_long_report_is_cut_from_its_end() {
    let message = "x".repeat(200) + "\n";
    let log: String = (0..30)
        .map(|i| format!("---- t{i} stdout ----\n{message}"))
        .collect();
    let said = report(&log);
    assert!(said.len() <= 3001, "{}", said.len());
    assert!(said.contains("failed test: t29\n"), "{said}");
}

#[test]
fn a_step_that_names_no_test_gives_its_first_error_else_its_last_lines() {
    let said = report("   Compiling x\nerror[E0425]: no `y`\n --> src/a.rs:1:1\n");
    assert_eq!(said.trim_end(), "error[E0425]: no `y`\n --> src/a.rs:1:1");
    let lines: String = (1..=60).map(|i| format!("line {i}\n")).collect();
    let said = report(&lines);
    assert!(
        said.starts_with("line 21\n") && said.contains("line 60\n"),
        "{said}"
    );
}
