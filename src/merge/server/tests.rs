use super::*;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn build(job: &str, conclusion: Option<&str>) -> Check {
    Check {
        name: Some(job.into()),
        conclusion: conclusion.map(str::to_string),
        ..Check::default()
    }
}

#[test]
fn only_a_full_commit_is_pushed_to_a_full_branch() {
    assert_eq!(
        refspec(SHA, "base").unwrap(),
        format!("{SHA}:refs/heads/base")
    );
    // An empty source would delete the branch.
    for sha in ["", &SHA[..12], "HEAD"] {
        assert!(refspec(sha, "base").is_err(), "{sha:?}");
    }
    for branch in ["", "-f", "a b", "a:b", "+a", "a*"] {
        assert!(refspec(SHA, branch).is_err(), "{branch:?}");
    }
}

#[test]
fn every_build_of_the_commit_and_every_required_job_has_to_be_green() {
    let required = ["check".to_string()];
    let ok = build("check", Some("SUCCESS"));
    let judged = |builds: &[Check]| judge(&required, builds, SHA).err().unwrap_or_default();
    assert_eq!(judged(std::slice::from_ref(&ok)), "");
    assert!(judged(&[]).contains("nothing has run"));
    let other = build("lint", Some("SUCCESS"));
    assert!(judged(&[other]).contains("check has no build"));
    // One parameter set of a job red, and another job's build.
    for bad in [
        build("check", Some("FAILURE")),
        build("lint", Some("FAILURE")),
    ] {
        let green = build("check", Some("SUCCESS"));
        assert!(judged(&[green, bad]).contains("is failure"));
    }
    assert!(judged(&[build("check", None)]).contains("not finished"));
    assert!(judged(&[build("check", Some("CANCELLED"))]).contains("cancelled"));
}

/// In a checkout whose settings would push a tag along and run a hook: one ref goes out.
#[tokio::test]
async fn one_ref_goes_out_and_no_hook_runs() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path();
    let sh = |script: &str| {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", &format!("set -e; {script}")]).current_dir(t);
        for (k, v) in [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
        ] {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        assert!(out.status.success(), "{script}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    sh("git init -q --bare -b base origin.git && git clone -q origin.git co 2>/dev/null");
    sh("cd co && git commit -q --allow-empty -m one && git push -q origin HEAD:refs/heads/base");
    sh("cd co && git commit -q --allow-empty -m two && git tag -a -m along v1");
    sh("cd co && git config push.followTags true && git config push.recurseSubmodules on-demand");
    crate::write_script(
        &t.join("co/.git/hooks/pre-push"),
        &format!("#!/bin/sh\ntouch '{}'\n", t.join("hooked").display()),
    );
    let commit = sh("git -C co rev-parse HEAD");
    let url = t.join("origin.git").display().to_string();
    let to = refspec(&commit, "base").unwrap();
    let out = push_command(&t.join("co"), &url, &to)
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        sh("git -C origin.git for-each-ref --format='%(refname) %(objectname)'"),
        format!("refs/heads/base {commit}")
    );
    assert!(!t.join("hooked").exists(), "a hook of the checkout ran");
}

#[test]
fn a_named_job_is_met_by_its_own_builds_and_no_others() {
    for name in ["check", "check: [red]", "check: [a, b]", "check 2/3"] {
        assert!(of_job(name, "check"), "{name}");
    }
    for name in [
        "checks",
        "check-docs",
        "check docs",
        "check 2/x",
        "pre check",
    ] {
        assert!(!of_job(name, "check"), "{name}");
    }
}

#[tokio::test]
async fn only_exit_one_says_a_head_does_not_hold_the_base() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(dir.path()).args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
        ]);
        let out = cmd.args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "a"]);
    let a = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "b"]);
    let b = git(&["rev-parse", "HEAD"]);
    assert!(holds(dir.path(), &a, &b).await.unwrap());
    assert!(!holds(dir.path(), &b, &a).await.unwrap());
    let e = holds(dir.path(), &a, &"9".repeat(40)).await.unwrap_err();
    assert!(e.to_string().contains("git merge-base in"), "{e}");
}
