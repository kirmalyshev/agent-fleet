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
