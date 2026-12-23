//! Whether CI on a base branch is red (#1433). Most PRs take their macOS check after the merge,
//! so a red branch is told to the leads and the coordinator, and `agent-fleet merge` takes only
//! its fix. Read from GitHub each time: nothing is stored, and the next green run clears it.

use anyhow::{Context, Result};
use serde_json::Value;

use crate::event::{Level, MsgSent};

/// One workflow whose newest finished push run on the branch failed.
#[derive(Debug, PartialEq)]
pub struct Red {
    pub workflow: String,
    /// The newest green run's commit; `None` when none of the runs read is green.
    pub green: Option<String>,
    /// The commits that failed since, newest first; never empty.
    pub failed: Vec<String>,
    /// The newest failed run.
    pub run: u64,
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

impl Red {
    /// What failed and since when; `told` finds an episode again by `since`.
    pub fn says(&self) -> String {
        format!(
            "{} failed at {}, {}",
            self.workflow,
            short(&self.failed[0]),
            self.since()
        )
    }

    fn since(&self) -> String {
        match &self.green {
            Some(g) => format!("green last at {}", short(g)),
            None => "no green run among the last read".into(),
        }
    }
}

/// `push` is the branch's push runs, newest first; `pulls` some `pull_request` runs. Only a
/// workflow that also checks PRs counts: a failed deploy does not stop merges. A run still
/// going, cancelled or skipped says nothing.
pub fn judge(push: &Value, pulls: &Value) -> Vec<Red> {
    let list = |v: &'_ Value| v.as_array().cloned().unwrap_or_default();
    let name = |r: &Value| r["workflowName"].as_str().unwrap_or_default().to_string();
    let checks_prs: std::collections::BTreeSet<String> = list(pulls).iter().map(name).collect();
    let runs = list(push);
    let mut out = Vec::new();
    for workflow in checks_prs {
        let mut red: Option<Red> = None;
        for r in runs.iter().filter(|r| name(r) == workflow) {
            let sha = r["headSha"].as_str().unwrap_or_default().to_string();
            match r["conclusion"].as_str() {
                Some("failure" | "timed_out" | "startup_failure") => red
                    .get_or_insert_with(|| Red {
                        workflow: workflow.clone(),
                        green: None,
                        failed: Vec::new(),
                        run: r["databaseId"].as_u64().unwrap_or_default(),
                    })
                    .failed
                    .push(sha),
                Some("success") => {
                    if let Some(red) = &mut red {
                        red.green = Some(sha);
                    }
                    break;
                }
                _ => {}
            }
        }
        out.extend(red);
    }
    out
}

async fn gh(bin: &str, args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new(bin)
        .args(args)
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(60), out)
        .await
        .context("gh: no answer in 60 s")??;
    anyhow::ensure!(
        out.status.success(),
        "gh {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The red workflows of `repo`'s `branch`.
pub async fn read(bin: &str, repo: &str, branch: &str) -> Result<Vec<Red>> {
    let runs = |args: &'static [&'static str], extra: Vec<String>| async move {
        let mut all = vec!["run", "list", "-R", repo, "--limit", "50"];
        all.extend(args);
        all.extend(extra.iter().map(String::as_str));
        let out = gh(bin, &all).await?;
        serde_json::from_str::<Value>(&out).context("gh run list: bad JSON")
    };
    let push = runs(
        &[
            "--event",
            "push",
            "--json",
            "workflowName,conclusion,headSha,databaseId",
        ],
        vec!["--branch".into(), branch.into()],
    )
    .await?;
    // Nothing failed: no second call.
    if !push.as_array().is_some_and(|a| {
        a.iter()
            .any(|r| !matches!(r["conclusion"].as_str(), Some("success" | "cancelled" | "")))
    }) {
        return Ok(Vec::new());
    }
    let pulls = runs(
        &["--event", "pull_request", "--json", "workflowName"],
        Vec::new(),
    )
    .await?;
    Ok(judge(&push, &pulls))
}

/// The red workflows of `repo`'s default branch, with its name; nothing for a repository whose
/// effective `[merge]` (`machine` is this machine's) has no gate, as `agent-fleet merge` judges.
pub async fn read_gated(
    bin: &str,
    repo: &str,
    machine: &crate::merge::Config,
) -> Result<Option<(String, Vec<Red>)>> {
    let path = format!("repos/{repo}");
    let branch = gh(bin, &["api", &path, "--jq", ".default_branch"]).await?;
    let branch = branch.trim().to_string();
    let reds = read(bin, repo, &branch).await?;
    // The config is read only for a red branch.
    if reds.is_empty()
        || crate::merge::config(bin, repo, &branch, machine)
            .await?
            .gate
            .is_none()
    {
        return Ok(None);
    }
    Ok(Some((branch, reds)))
}

/// Whether a PR body names itself the fix: a line `Fixes-main: <sha>` whose sha (7 hex digits
/// or more) starts one of the failed commits.
pub fn fix_named(body: &str, reds: &[Red]) -> bool {
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("Fixes-main:"))
        .map(|v| v.trim().to_ascii_lowercase())
        .any(|v| {
            v.len() >= 7
                && reds
                    .iter()
                    .any(|r| r.failed.iter().any(|sha| sha.starts_with(&v)))
        })
}

/// The tells one tick owes for a red branch: one per workflow to the coordinator and each up
/// lead that may work for `repo`, and none while the same one (the same last green run) is in
/// its mail or in `spooled`.
pub fn rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    reds: &[Red],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let kind = crate::event::TellKind::Checks.wire();
    let reference = format!("{repo}@{branch}");
    let leads = s
        .roles
        .iter()
        .filter(|(id, r)| {
            matches!(r.level, Level::DomainLead | Level::ImplementationLead)
                && s.agents.contains_key(id.as_str())
                && s.leads_repo(id, repo) != Some(false)
        })
        .map(|(id, _)| id.as_str());
    let to: std::collections::BTreeSet<&str> = s.coordinator().into_iter().chain(leads).collect();
    let mut out = Vec::new();
    for red in reds {
        let text = format!(
            "{branch} is red: {}; `agent-fleet merge` takes only a PR whose body has `Fixes-main: {}`",
            red.says(),
            short(&red.failed[0])
        );
        let (workflow, since) = (format!(" {} failed at ", red.workflow), red.since());
        for to in &to {
            let same = |t: &str, k: &str, r: &str, text: &str| {
                t == *to
                    && k == kind
                    && r.eq_ignore_ascii_case(&reference)
                    && text.contains(&workflow)
                    && text.contains(&since)
            };
            let told = s
                .mail
                .values()
                .map(|m| &m.msg)
                .any(|m| same(&m.to, &m.kind, &m.reference, &m.text))
                || spooled
                    .iter()
                    .any(|m| same(&m.to, &m.kind, &m.reference, &m.text));
            if !told {
                out.push(MsgSent {
                    to: to.to_string(),
                    kind: kind.into(),
                    reference: reference.clone(),
                    text: text.clone(),
                    closes: Vec::new(),
                    group: None,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known};
    use serde_json::json;

    fn run(workflow: &str, conclusion: &str, sha: &str, id: u64) -> Value {
        json!({"workflowName": workflow, "conclusion": conclusion, "headSha": sha, "databaseId": id})
    }

    fn pulls() -> Value {
        json!([{"workflowName": "ci"}])
    }

    #[test]
    fn the_newest_finished_run_of_a_pr_workflow_decides() {
        let red = |push: Value| judge(&push, &pulls());
        // Running and cancelled runs say nothing; a deploy that checks no PR does not count.
        let push = json!([
            run("ci", "", "eeeeeeeeee", 5),
            run("deploy", "failure", "eeeeeeeeee", 9),
            run("ci", "cancelled", "dddddddddd", 4),
            run("ci", "failure", "cccccccccc", 3),
            run("ci", "failure", "bbbbbbbbbb", 2),
            run("ci", "success", "aaaaaaaaaa", 1),
        ]);
        assert_eq!(
            red(push),
            [Red {
                workflow: "ci".into(),
                green: Some("aaaaaaaaaa".into()),
                failed: vec!["cccccccccc".into(), "bbbbbbbbbb".into()],
                run: 3,
            }]
        );
        let cleared = json!([
            run("ci", "success", "dddddddddd", 4),
            run("ci", "failure", "cccccccccc", 3),
        ]);
        assert!(red(cleared).is_empty());
        assert!(red(json!([])).is_empty());
        assert_eq!(
            red(json!([run("ci", "timed_out", "cccccccccc", 3)]))[0].green,
            None
        );
    }

    fn reds() -> Vec<Red> {
        vec![Red {
            workflow: "ci".into(),
            green: Some("aaaaaaaaaa".into()),
            failed: vec!["cccccccccc".into()],
            run: 3,
        }]
    }

    #[test]
    fn a_fix_names_a_failed_commit_on_its_own_line() {
        assert!(fix_named("why\n\nFixes-main: ccccccc\n", &reds()));
        assert!(fix_named("Fixes-main: CCCCCCCCCC", &reds()));
        for body in [
            "",
            "Fixes-main: cccc",
            "Fixes-main: aaaaaaaaaa",
            "see Fixes-main: ccccccc",
            "Fixes-main:",
        ] {
            assert!(!fix_named(body, &reds()), "{body}");
        }
    }

    #[test]
    fn a_red_episode_is_told_once_to_the_coordinator_and_the_leads() {
        let mut s = crate::state::State::default();
        for (name, level) in [
            ("root", "root-coordinator"),
            ("lead", "domain-lead"),
            ("imp", "implementer"),
        ] {
            let id = format!("agent:h/s/{name}");
            let up = json!({"agent": id, "host": "host:h", "state": "idle"});
            let role = json!({"agent": id, "level": level});
            for body in [
                Known::AgentUp(serde_json::from_value(up).unwrap()),
                Known::AgentRole(serde_json::from_value(role).unwrap()),
            ] {
                let by = Actor {
                    kind: ActorKind::Agent,
                    id: id.clone(),
                };
                s.apply(&Envelope::new(by, "p", body).into_event());
            }
        }
        let got = rings(&s, "o/r", "main", &reds(), &[]);
        let to: Vec<&str> = got.iter().map(|m| m.to.as_str()).collect();
        assert_eq!(to, ["agent:h/s/lead", "agent:h/s/root"]);
        assert_eq!(got[0].reference, "o/r@main");
        assert!(
            got[0].text.contains("green last at aaaaaaaa"),
            "{}",
            got[0].text
        );
        assert!(
            got[0].text.contains("Fixes-main: cccccccc"),
            "{}",
            got[0].text
        );
        let mut again = reds();
        again[0].failed.insert(0, "dddddddddd".into());
        assert!(
            rings(&s, "o/r", "main", &again, &got).is_empty(),
            "the same episode"
        );
        again[0].green = Some("eeeeeeeeee".into());
        assert_eq!(rings(&s, "o/r", "main", &again, &got).len(), 2, "a new one");
    }

    #[tokio::test]
    async fn only_a_gated_repository_has_a_red_branch_to_tell() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fleet.toml");
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            &format!(
                r#"#!/bin/sh
case "$*" in
  "api repos/o/r --jq .default_branch") echo main ;;
  *"--event push"*) echo '[{{"workflowName":"ci","conclusion":"failure","headSha":"cccccccccc","databaseId":3}}]' ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  *contents*) cat {} 2>/dev/null || {{ echo "gh: Not Found (HTTP 404)" >&2; exit 1; }} ;;
  *) exit 3 ;;
esac
"#,
                file.display()
            ),
        );
        let gh = gh.to_str().unwrap();
        let gated = crate::merge::Config {
            gate: Some("gate.sh".into()),
            ..Default::default()
        };
        let open = crate::merge::Config::default();
        assert_eq!(read_gated(gh, "o/r", &open).await.unwrap(), None);
        let (branch, reds) = read_gated(gh, "o/r", &gated).await.unwrap().unwrap();
        assert_eq!((branch.as_str(), reds.len()), ("main", 1));
        // The repository's own file wins wholesale over the machine's.
        std::fs::write(&file, "[merge]\n").unwrap();
        assert_eq!(read_gated(gh, "o/r", &gated).await.unwrap(), None);
        std::fs::write(&file, "[merge]\ngate = \"gate.sh\"\n").unwrap();
        assert!(read_gated(gh, "o/r", &open).await.unwrap().is_some());
    }
}
