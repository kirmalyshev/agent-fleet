//! `[merge] label_checks` (#1563): a label a PR carries asks for a check run of the approved
//! head that the required checks do not hold, as `mac` asks for `build-macos`. Read when the
//! merge is admitted and again right before it, so a label put on meanwhile counts.

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::{Ask, enc, short};
use crate::fleet_config::LabelCheck;

#[derive(Deserialize)]
struct Runs {
    check_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    status: String,
    conclusion: Option<String>,
}

/// Refuses unless every check the PR's labels ask for passed at `sha`. What cannot be read
/// refuses too.
pub(super) async fn hold(a: &Ask<'_>, sha: &str, rules: &[LabelCheck]) -> Result<()> {
    if rules.is_empty() {
        return Ok(());
    }
    let (n, pr) = (a.pr, a.pr.to_string());
    let args = [
        "pr",
        "view",
        &pr,
        "-R",
        a.repo,
        "--json",
        "labels",
        "--jq",
        ".labels[].name",
    ];
    let labels = a
        .run_gh(&args, &[])
        .await
        .with_context(|| format!("#{n}: its labels are unreadable"))?;
    for rule in rules {
        if !labels.lines().any(|l| l == rule.label) {
            continue;
        }
        let path = format!(
            "repos/{}/commits/{sha}/check-runs?per_page=100&check_name={}",
            a.repo,
            enc(&rule.check)
        );
        let unreadable = || format!("#{n}: the check runs of {} are unreadable", short(sha));
        let out = a
            .run_gh(&["api", &path], &[])
            .await
            .with_context(unreadable)?;
        let runs: Runs = serde_json::from_str(&out).with_context(unreadable)?;
        // Run again, a check has one run for each: only the newest says how it stands.
        let is = match runs.check_runs.into_iter().max_by_key(|r| r.id) {
            None if rule.if_run => continue,
            None => "missing".to_string(),
            Some(r) if r.status != "completed" => r.status,
            Some(r) => match r.conclusion.as_deref() {
                Some("success") => continue,
                c => c.unwrap_or("without a conclusion").to_string(),
            },
        };
        bail!(
            "#{n}: the label `{}` asks for a successful `{}` at {}, and it is {is}: once it can pass, take the label off, add it again, and retry when the run is green",
            rule.label,
            rule.check,
            short(sha)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fake, H};

    const RULES: &str = r#"[merge]
label_checks = [{ label = "mac", check = "build-macos" }, { label = "mac", check = "bundle-macos", if_run = true }]
"#;

    fn fake(labels: &str, build: Option<&str>, bundle: Option<&str>) -> Fake {
        let f = Fake::new();
        f.put("fleet.toml", RULES);
        f.put("labels", labels);
        for (check, runs) in [("build-macos", build), ("bundle-macos", bundle)] {
            if let Some(runs) = runs {
                f.put(check, &format!(r#"{{"check_runs":[{runs}]}}"#));
            }
        }
        f
    }

    const NONE: &str = "";
    const GREEN: &str = r#"{"id":2,"status":"completed","conclusion":"success"}"#;

    #[tokio::test]
    async fn a_label_asks_for_its_checks_at_the_approved_head() {
        let ended = |c: &str| format!(r#"{{"id":2,"status":"completed","conclusion":"{c}"}}"#);
        let (skipped, failed, cancelled) = (ended("skipped"), ended("failure"), ended("cancelled"));
        let running = r#"{"id":3,"status":"in_progress","conclusion":null},{"id":2,"status":"completed","conclusion":"success"}"#;
        // (build's runs, bundle's runs, what the refusal says); `None`: GitHub does not answer.
        let cases = [
            (Some(GREEN), Some(GREEN), None),
            (Some(GREEN), Some(NONE), None),
            (None, Some(GREEN), Some("unreadable")),
            (Some(GREEN), None, Some("unreadable")),
            (
                Some(NONE),
                Some(GREEN),
                Some("`build-macos` at 012345678, and it is missing"),
            ),
            (Some(&skipped[..]), Some(GREEN), Some("it is skipped")),
            (Some(GREEN), Some(&skipped), Some("it is skipped")),
            (Some(running), Some(GREEN), Some("it is in_progress")),
            (Some(GREEN), Some(running), Some("it is in_progress")),
            (Some(&failed), Some(GREEN), Some("it is failure")),
            (
                Some(GREEN),
                Some(&cancelled),
                Some("`bundle-macos` at 012345678, and it is cancelled"),
            ),
        ];
        for (build, bundle, says) in cases {
            let f = fake("bug\nmac\n", build, bundle);
            let (r, _) = f.run(H, None).await;
            let e = r.err().map(|e| format!("{e:#}")).unwrap_or_default();
            match says {
                None => assert!(e.is_empty(), "{build:?} {bundle:?}: {e}"),
                Some(says) => {
                    assert!(e.contains(says), "{build:?} {bundle:?}: {e}");
                    assert!(!f.calls().contains("pr merge"), "merged: {e}");
                }
            }
        }
        // Without the label nothing is asked of the head.
        let f = fake("bug\n", Some(NONE), Some(NONE));
        f.run(H, None).await.0.unwrap();
        assert!(!f.calls().contains("check-runs"), "{}", f.calls());
    }

    #[tokio::test]
    async fn the_labels_are_read_again_right_before_the_merge() {
        let put_on = fake("", Some(NONE), Some(NONE));
        put_on.put("labels2", "mac\n");
        let e = format!("{:#}", put_on.run(H, None).await.0.unwrap_err());
        assert!(e.contains("it is missing"), "{e}");
        assert!(!put_on.calls().contains("pr merge"), "{e}");

        let taken_off = fake("mac\n", Some(GREEN), Some(GREEN));
        taken_off.put("labels2", "");
        taken_off.run(H, None).await.0.unwrap();
        let asked = taken_off.calls().matches("check-runs").count();
        assert_eq!(asked, 2, "only the first reading had the label");
    }
}
