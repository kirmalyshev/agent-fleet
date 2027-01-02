//! `setup --chat-skill` tells a new person to look at a chat's access mode and model (#3345).

#[allow(dead_code)]
mod common;
use common::ClosedHome as _;
use std::os::unix::fs::PermissionsExt as _;

#[test]
fn the_access_mode_is_told_when_the_skill_is_given_and_not_when_it_is_taken_away() {
    let t = tempfile::tempdir().unwrap();
    let t = t.path();
    // A stand-in: the command only looks whether the program is on PATH.
    let claude = t.join("claude");
    std::fs::write(&claude, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = t.as_os_str().to_owned();
    path.push(":");
    path.push(common::closed_path());
    let run = |args: &[&str]| {
        let out = common::agent_fleet_clear()
            .env("PATH", &path)
            .args(["setup", "--chat-skill"])
            .args(args)
            .env("AGENT_FLEET_HOME", t.join("data"))
            .closed_home(t)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let told = "In T3 Code, choose the access mode and the model of a chat before your first \
                message: a new chat may start with Full access, where it runs anything without \
                asking. To be asked first, pick Supervised; what your own settings allow still \
                runs without asking.";
    let given = run(&[]);
    assert!(given.contains(told), "{given}");
    let taken = run(&["--remove"]);
    assert!(taken.contains("SKILL.md"), "{taken}");
    assert!(!taken.contains("T3 Code"), "{taken}");
}
