//! What `repo check` and `repo add` say of a repository's own commands (#2895): only what is
//! known. Without a command the fleet calls, that is "not known", never "not there".

#[allow(dead_code)]
mod common;
use common::ClosedHome as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

const JOBS: [&str; 4] = [
    "prepare a new worktree",
    "clean up after a worktree",
    "clean leftovers",
    "list what is left",
];
const SCRIPTS: [&str; 4] = ["ready", "retire", "clean", "left"];
const HINT: &str = "One of your agents can look: agent-fleet repo sample team/app";
const DOUBT: &str = "The fleet does not know whether team/app has commands for ";
const DEV_CLEAN: &str = "not used by the fleet: `./dev clean` seems to be there, not tried";
const DEV: &str = "#!/bin/sh\ncase $1 in\n  clean) ;;\nesac\n";

fn run(t: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .env("PATH", common::closed_path())
        .current_dir(t.join("co"))
        .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
        .env("AGENT_FLEET_HOME", t.join("data"))
        .closed_home(t)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn fleet(t: &Path, args: &[&str]) -> String {
    run(t, env!("CARGO_BIN_EXE_agent-fleet"), args)
}

/// A checkout of `team/app` with nothing in it, connected.
fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let t = d.path();
    std::fs::create_dir(t.join("co")).unwrap();
    run(t, "git", &["init", "-q", "-b", "main"]);
    let origin = "https://git.example.org/team/app.git";
    run(t, "git", &["remote", "add", "origin", origin]);
    fleet(t, &["init"]);
    fleet(t, &["repo", "add", "team/app", "--no-forge"]);
    commit(t);
    d
}

/// Everything committed and `origin/HEAD` on it.
fn commit(t: &Path) {
    let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let git = |args: &[&str]| run(t, "git", &[&who[..], args].concat());
    git(&["add", "-A"]);
    git(&["commit", "-qm", "c", "--allow-empty"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let head = ["refs/remotes/origin/HEAD", "refs/remotes/origin/main"];
    git(&["symbolic-ref", head[0], head[1]]);
}

fn put(t: &Path, rel: &str, text: &str, mode: u32) {
    let at = t.join("co").join(rel);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(&at, text).unwrap();
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// What `said` says of `job`.
fn of<'a>(said: &'a str, job: &str) -> &'a str {
    let line = said.lines().find_map(|l| l.trim().strip_prefix(job));
    line.unwrap_or_else(|| panic!("no line for {job:?}: {said}"))
        .trim()
}

#[test]
fn a_repository_with_nothing_is_not_known_and_not_judged() {
    let d = repo();
    let t = d.path();
    let check = fleet(t, &["repo", "check"]);
    let add = fleet(t, &["repo", "add", "team/app", "--no-forge"]);
    for said in [&check, &add] {
        assert!(!said.contains("not there"), "{said}");
        for job in JOBS {
            assert!(of(said, job).starts_with("not known. "), "{said}");
        }
        assert!(said.contains(&format!("{DOUBT}these. {HINT}")), "{said}");
        for untrue in ["only reads", "nobody has looked", "scripts:"] {
            assert!(!said.contains(untrue), "{said}");
        }
    }
}

#[test]
fn four_scripts_in_use_leave_nothing_open() {
    let d = repo();
    let t = d.path();
    for s in SCRIPTS {
        put(t, &format!(".agent-fleet/{s}.sh"), "#!/bin/sh\n", 0o755);
    }
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    for (job, s) in JOBS.into_iter().zip(SCRIPTS) {
        assert_eq!(of(&said, job), format!("uses .agent-fleet/{s}.sh"));
    }
    assert!(!said.contains("not known"), "{said}");
    assert!(!said.contains(HINT), "{said}");
}

#[test]
fn a_broken_one_stands_out_beside_an_unknown_one() {
    let d = repo();
    let t = d.path();
    put(t, ".agent-fleet/retire.sh", "#!/bin/sh\n", 0o644);
    put(t, ".agent-fleet/clean.sh", "#!/bin/no-such\n", 0o755);
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    let broken = "! cannot be used: ";
    let retire = of(&said, JOBS[1]);
    assert!(retire.starts_with(broken), "{said}");
    assert!(retire.contains(".agent-fleet/retire.sh"), "{said}");
    let clean = of(&said, JOBS[2]);
    assert!(clean.starts_with(broken), "{said}");
    assert!(clean.contains(".agent-fleet/clean.sh"), "{said}");
    assert!(clean.contains("/bin/no-such"), "{said}");
    for job in [JOBS[0], JOBS[3]] {
        assert!(of(&said, job).starts_with("not known. "), "{said}");
    }
    assert!(said.contains(&format!("{DOUBT}the rest. {HINT}")), "{said}");
}

#[test]
fn the_commands_of_fleet_toml_are_named_and_a_broken_one_too() {
    let d = repo();
    let t = d.path();
    let toml = "ready = \"./dev setup\"\nretire = \"./dev retire\"\n\
                [sweep]\nclean = [\"./dev\", \"clean\"]\nleft = [\"./dev\", \"left\"]\n";
    put(t, ".agent-fleet/fleet.toml", toml, 0o644);
    put(t, "dev", "#!/bin/sh\n", 0o755);
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    for (job, command) in JOBS.into_iter().zip(["setup", "retire", "clean", "left"]) {
        assert_eq!(of(&said, job), format!("uses ./dev {command}"));
    }
    assert!(!said.contains(HINT), "{said}");
    std::fs::remove_file(t.join("co/dev")).unwrap();
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    for job in JOBS {
        let is = of(&said, job);
        assert!(is.starts_with("! cannot be used: "), "{said}");
        assert!(is.contains("./dev"), "{said}");
    }
}

#[test]
fn the_unedited_samples_are_not_used() {
    let d = repo();
    let t = d.path();
    fleet(t, &["repo", "sample", "--write"]);
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    for job in JOBS {
        assert_eq!(of(&said, job), "still the unedited sample, not used");
    }
    assert!(said.contains(HINT), "{said}");
}

#[test]
fn a_dev_clean_that_was_seen_is_named_and_not_called_unknown() {
    let d = repo();
    let t = d.path();
    put(t, "dev", DEV, 0o755);
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    assert_eq!(of(&said, JOBS[2]), DEV_CLEAN);
    assert!(said.contains(&format!("{DOUBT}the rest. {HINT}")), "{said}");
    fleet(t, &["repo", "sample", "--write"]);
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    assert_eq!(of(&said, JOBS[2]), DEV_CLEAN, "beside the sample");
}

#[test]
fn where_only_the_dev_clean_is_open_an_agent_can_look_and_nothing_is_doubted() {
    let d = repo();
    let t = d.path();
    put(t, "dev", DEV, 0o755);
    for s in ["ready", "retire", "left"] {
        put(t, &format!(".agent-fleet/{s}.sh"), "#!/bin/sh\n", 0o755);
    }
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    assert_eq!(of(&said, JOBS[2]), DEV_CLEAN);
    assert!(said.lines().any(|l| l == HINT), "{said}");
    assert!(!said.contains(DOUBT), "{said}");
    // The fleet's own use of it wins over what was seen.
    let toml = "[sweep]\nclean = [\"./dev\", \"clean\"]\n";
    put(t, ".agent-fleet/fleet.toml", toml, 0o644);
    commit(t);
    let said = fleet(t, &["repo", "check"]);
    assert_eq!(of(&said, JOBS[2]), "uses ./dev clean");
    assert!(!said.contains(HINT), "{said}");
}
