//! `prepare-downgrade --apply` through the real binary (#2823). Only a person may run it, so this
//! runs where no agent sits: on GitHub, where it never skips, so a green run there means it ran.
//! Elsewhere it passes without running.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

/// What an agent of a fleet, or of a terminal of one, has in its environment.
const MARKS: [&str; 4] = [
    "HERDR_ENV",
    "HERDR_PANE_ID",
    "T3CODE_THREAD_ID",
    "CLAUDECODE",
];

#[test]
fn apply_in_a_runner_takes_the_keys_out_and_keeps_the_old_file() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("SKIPPED: not on GitHub; `prepare-downgrade --apply` was not run");
        return;
    }
    let marked: Vec<&str> = (MARKS.into_iter())
        .filter(|m| std::env::var_os(m).is_some())
        .collect();
    assert!(
        marked.is_empty(),
        "an agent's mark in the runner: {marked:?}"
    );
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let file = cfg.join("fleet.toml");
    let before = "# mine\n[merge]\nmode = \"ask\"\nhost = \"h\"\n";
    std::fs::write(&file, before).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let run = || {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(["prepare-downgrade", "--apply"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.path())
            .env("AGENT_FLEET_HOME", dir.path().join("data"))
            .env("AGENT_FLEET_CONFIG_DIR", &cfg)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        said
    };
    let said = run();
    let kept = cfg.join("fleet.toml.before-downgrade");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "# mine\n[merge]\nhost = \"h\"\n"
    );
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), before);
    for at in [&file, &kept] {
        let mode = std::fs::metadata(at).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{}", at.display());
    }
    assert!(said.contains("The way back: cp "), "{said}");
    // Nothing is left for any release, so nothing is written and no second copy is kept.
    let again = run();
    let nothing = format!("{}: nothing an older version refuses.\n", file.display());
    assert!(again.contains(&nothing), "{again}");
    assert!(!cfg.join("fleet.toml.before-downgrade.2").exists());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "# mine\n[merge]\nhost = \"h\"\n"
    );
}
