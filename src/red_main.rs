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

/// A run that failed only because GitHub cancelled a job before any of its steps ran (#320's
/// proof): it says nothing about the commit.
#[derive(Debug, PartialEq)]
pub struct Dropped {
    pub workflow: String,
    pub sha: String,
    pub run: u64,
}

/// What a branch's CI says.
#[derive(Debug, Default, PartialEq)]
pub struct Ci {
    pub red: Vec<Red>,
    /// Newer than the failure or the green run that decided, so still owed a re-run.
    pub dropped: Vec<Dropped>,
}

fn failed(run: &Value) -> bool {
    matches!(
        run["conclusion"].as_str(),
        Some("failure" | "timed_out" | "startup_failure")
    )
}

/// Whether a failed run's jobs (`GET repos/<repo>/actions/runs/<id>/jobs`) prove nothing: all
/// are listed, some did not pass, and each of those never ran.
fn no_job_failed(v: &Value) -> bool {
    let Some(jobs) = v["jobs"].as_array() else {
        return false;
    };
    let mut bad = jobs
        .iter()
        .filter(|j| {
            !matches!(
                j["conclusion"].as_str(),
                Some("success" | "skipped" | "neutral")
            )
        })
        .peekable();
    v["total_count"].as_u64() == Some(jobs.len() as u64)
        && bad.peek().is_some()
        && bad.all(crate::merge::never_ran)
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
                _ if failed(r) => red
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

/// Whether `branch` requires any status check, by its protection or a ruleset.
async fn requires_checks(bin: &str, repo: &str, branch: &str) -> Result<bool> {
    let json = |out: String| serde_json::from_str::<Value>(&out).context("gh api: bad JSON");
    let at = format!("repos/{repo}/branches/{branch}");
    let v = json(gh(bin, &["api", &at]).await?)?;
    let p = &v["protection"]["required_status_checks"];
    let listed = |k: &str| p[k].as_array().is_some_and(|a| !a.is_empty());
    if p["enforcement_level"] != "off" && (listed("contexts") || listed("checks")) {
        return Ok(true);
    }
    let at = format!("repos/{repo}/rules/branches/{branch}");
    match gh(bin, &["api", &at]).await {
        Ok(out) => Ok(json(out)?
            .as_array()
            .is_some_and(|a| a.iter().any(|r| r["type"] == "required_status_checks"))),
        // A private repository on a free plan can have no ruleset: GitHub says so with a 403.
        Err(e) if format!("{e:#}").contains("Upgrade to GitHub Pro") => Ok(false),
        Err(e) => Err(e),
    }
}

/// What CI says of `repo`'s `branch`, for a repository with a `[merge] gate`: nothing when the
/// branch requires no status check, for then the gate alone decides. The jobs are read only for
/// failed runs, newest first, down to the first that really failed; jobs that cannot be read
/// leave the run failed.
pub async fn read(bin: &str, repo: &str, branch: &str) -> Result<Ci> {
    let runs = |args: &'static [&'static str], extra: Vec<String>| async move {
        let mut all = vec!["run", "list", "-R", repo, "--limit", "50"];
        all.extend(args);
        all.extend(extra.iter().map(String::as_str));
        let out = gh(bin, &all).await?;
        serde_json::from_str::<Value>(&out).context("gh run list: bad JSON")
    };
    let mut push = runs(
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
        return Ok(Ci::default());
    }
    // Asked only now: a green branch costs no further call.
    if !requires_checks(bin, repo, branch).await? {
        return Ok(Ci::default());
    }
    let pulls = runs(
        &["--event", "pull_request", "--json", "workflowName"],
        Vec::new(),
    )
    .await?;
    let mut dropped = Vec::new();
    let mut decided = std::collections::HashSet::new();
    let checks_prs: std::collections::HashSet<&str> = pulls
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["workflowName"].as_str())
        .collect();
    for r in push.as_array_mut().into_iter().flatten() {
        let workflow = r["workflowName"].as_str().unwrap_or_default().to_string();
        if !checks_prs.contains(workflow.as_str()) || decided.contains(&workflow) {
            continue;
        }
        if r["conclusion"] == "success" {
            decided.insert(workflow);
        } else if failed(r) {
            let run = r["databaseId"].as_u64().unwrap_or_default();
            let path = format!("repos/{repo}/actions/runs/{run}/jobs?per_page=100");
            let jobs = gh(bin, &["api", &path]).await.ok();
            let jobs = jobs.and_then(|o| serde_json::from_str::<Value>(&o).ok());
            if let Some(j) = jobs.filter(no_job_failed) {
                // A re-run would help a cancelled job, not a refused one: only it is told.
                let cancelled = |a: &Vec<Value>| a.iter().any(crate::merge::cancelled_unrun);
                if j["jobs"].as_array().is_some_and(cancelled) {
                    let sha = r["headSha"].as_str().unwrap_or_default().to_string();
                    dropped.push(Dropped { workflow, sha, run });
                }
                r["conclusion"] = "cancelled".into();
            } else {
                decided.insert(workflow);
            }
        }
    }
    Ok(Ci {
        red: judge(&push, &pulls),
        dropped,
    })
}

/// What CI says of `repo`'s default branch, with its name; nothing for a repository whose
/// effective `[merge]` (`machine` is this machine's) has no gate, as `agent-fleet merge` judges.
pub async fn read_gated(
    bin: &str,
    repo: &str,
    machine: &crate::merge::Config,
) -> Result<Option<(String, Ci)>> {
    let path = format!("repos/{repo}");
    let branch = gh(bin, &["api", &path, "--jq", ".default_branch"]).await?;
    let branch = branch.trim().to_string();
    let ci = read(bin, repo, &branch).await?;
    // The config is read only when there is something to say.
    if ci == Ci::default()
        || crate::merge::config(bin, repo, &branch, machine)
            .await?
            .gate
            .is_none()
    {
        return Ok(None);
    }
    Ok(Some((branch, ci)))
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

/// Whether `to` has the `CHECKS` tell of `reference` with all of `marks`, in its mail or spooled.
fn told(
    s: &crate::state::State,
    spooled: &[MsgSent],
    to: &str,
    reference: &str,
    marks: &[&str],
) -> bool {
    s.mail
        .values()
        .map(|m| &m.msg)
        .map(|m| (&m.to, &m.kind, &m.reference, &m.text))
        .chain(
            spooled
                .iter()
                .map(|m| (&m.to, &m.kind, &m.reference, &m.text)),
        )
        .any(|(t, k, r, text)| {
            t == to
                && *k == crate::event::TellKind::Checks.wire()
                && r.eq_ignore_ascii_case(reference)
                && marks.iter().all(|m| text.contains(m))
        })
}

fn checks(to: &str, reference: &str, text: String) -> MsgSent {
    MsgSent {
        to: to.into(),
        kind: crate::event::TellKind::Checks.wire().into(),
        reference: reference.into(),
        text,
        closes: Vec::new(),
        group: None,
    }
}

/// One tell to the coordinator for each dropped run: nothing checked that commit there.
pub fn dropped_rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    dropped: &[Dropped],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let Some(to) = s.coordinator() else {
        return Vec::new();
    };
    dropped
        .iter()
        .filter_map(|d| {
            let mark = format!("run {} ", d.run);
            (!told(s, spooled, to, &reference, &[&mark])).then(|| {
                let text = format!(
                    "{branch}: {mark}of {} at {} never ran a cancelled job, so it checked nothing there; `gh run rerun {} --failed -R {repo}`",
                    d.workflow,
                    short(&d.sha),
                    d.run
                );
                checks(to, &reference, text)
            })
        })
        .collect()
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
            if !told(s, spooled, to, &reference, &[&workflow, &since]) {
                out.push(checks(to, &reference, text.clone()));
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
  "api repos/o/r/branches/main") echo '{{"protection":{{"required_status_checks":{{"contexts":["build"]}}}}}}' ;;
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
        let (branch, ci) = read_gated(gh, "o/r", &gated).await.unwrap().unwrap();
        assert_eq!((branch.as_str(), ci.red.len()), ("main", 1));
        // The repository's own file wins wholesale over the machine's.
        std::fs::write(&file, "[merge]\n").unwrap();
        assert_eq!(read_gated(gh, "o/r", &gated).await.unwrap(), None);
        std::fs::write(&file, "[merge]\ngate = \"gate.sh\"\n").unwrap();
        assert!(read_gated(gh, "o/r", &open).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_branch_that_requires_no_check_is_not_judged_by_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let none = r#"{"protection":{"required_status_checks":{"enforcement_level":"off","contexts":[]}}}"#;
        let ruled = r#"[{"type":"required_status_checks"}]"#;
        let free = "echo 'gh: Upgrade to GitHub Pro or make this repository public (HTTP 403)' >&2; exit 1";
        let script = |rules: &str| {
            format!(
                r#"#!/bin/sh
case "$*" in
  *"--event push"*) echo '[{{"workflowName":"ci","conclusion":"failure","headSha":"cccccccccc","databaseId":3}}]' ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  "api repos/o/r/branches/main") echo '{none}' ;;
  "api repos/o/r/rules/branches/main") {rules} ;;
  *runs/3/jobs*) exit 1 ;;
  *) exit 3 ;;
esac
"#
            )
        };
        let bin = gh.to_str().unwrap();
        for rules in ["echo '[]'", free] {
            crate::write_script(&gh, &script(rules));
            assert_eq!(
                read(bin, "o/r", "main").await.unwrap(),
                Ci::default(),
                "{rules}"
            );
        }
        // A ruleset requires checks as protection does, and one that cannot be read is no proof.
        crate::write_script(&gh, &script(&format!("echo '{ruled}'")));
        assert_eq!(read(bin, "o/r", "main").await.unwrap().red.len(), 1);
        crate::write_script(&gh, &script("exit 1"));
        assert!(read(bin, "o/r", "main").await.is_err());
    }

    fn job(conclusion: &str, steps: &[&str]) -> Value {
        let steps: Vec<Value> = steps
            .iter()
            .map(|c| json!({"name": "Run tests", "conclusion": c}))
            .collect();
        json!({"conclusion": conclusion, "steps": steps})
    }

    fn jobs(jobs: &[Value]) -> Value {
        json!({"total_count": jobs.len(), "jobs": jobs})
    }

    #[test]
    fn a_failed_run_says_nothing_only_when_no_job_of_it_ran_and_failed() {
        let (green, dropped) = (job("success", &["success"]), job("cancelled", &[]));
        assert!(no_job_failed(&jobs(&[green.clone(), dropped.clone()])));
        for (why, other) in [
            ("failed beside it", job("failure", &["failure"])),
            ("timed out", job("timed_out", &[])),
            ("cancelled after a step", job("cancelled", &["success"])),
        ] {
            assert!(!no_job_failed(&jobs(&[dropped.clone(), other])), "{why}");
        }
        // Nothing to explain the failure by, a list cut short, no list at all.
        assert!(!no_job_failed(&jobs(&[green])));
        assert!(!no_job_failed(&jobs(&[])));
        assert!(!no_job_failed(
            &json!({"total_count": 2, "jobs": [dropped]})
        ));
        assert!(!no_job_failed(&json!({})));
    }

    #[tokio::test]
    async fn a_dropped_run_is_passed_over_for_the_next_older_one_and_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let push = json!([
            run("ci", "failure", "dddddddddd", 4),
            run("ci", "failure", "cccccccccc", 3),
            run("ci", "success", "aaaaaaaaaa", 1),
        ]);
        let dropped = jobs(&[job("cancelled", &[])]);
        let real = jobs(&[job("failure", &["failure"])]);
        let script = |older: &str| {
            format!(
                r#"#!/bin/sh
case "$*" in
  *"--event push"*) echo '{push}' ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  *runs/4/jobs*) echo '{dropped}' ;;
  *runs/3/jobs*) {older} ;;
  "api repos/o/r/branches/main") echo '{{"protection":{{"required_status_checks":{{"contexts":["build"]}}}}}}' ;;
  *) exit 3 ;;
esac
"#
            )
        };
        let bin = gh.to_str().unwrap();
        crate::write_script(&gh, &script(&format!("echo '{dropped}'")));
        let ci = read(bin, "o/r", "main").await.unwrap();
        assert!(ci.red.is_empty(), "{ci:?}");
        assert_eq!(ci.dropped.len(), 2);

        // Jobs that cannot be read leave the run failed.
        for older in [format!("echo '{real}'"), "exit 1".into()] {
            crate::write_script(&gh, &script(&older));
            let ci = read(bin, "o/r", "main").await.unwrap();
            assert_eq!(ci.red[0].failed, ["cccccccccc"], "{older}");
            assert_eq!(ci.red[0].run, 3);
            assert_eq!(ci.dropped.len(), 1);
        }

        // Refused jobs (billing off) say nothing either, and no re-run is asked for.
        let refused = json!({"conclusion": "failure", "runner_name": "", "steps": []});
        let refused = jobs(&[refused]);
        crate::write_script(
            &gh,
            &script(&format!("echo '{refused}'"))
                .replace(&dropped.to_string(), &refused.to_string()),
        );
        let ci = read(bin, "o/r", "main").await.unwrap();
        assert_eq!(ci, Ci::default());
        crate::write_script(&gh, &script("exit 1"));

        let mut s = crate::state::State::default();
        let id = "agent:h/s/root".to_string();
        let up = json!({"agent": id, "host": "host:h", "state": "idle"});
        let role = json!({"agent": id, "level": "root-coordinator"});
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
        let ci = read(bin, "o/r", "main").await.unwrap();
        let got = dropped_rings(&s, "o/r", "main", &ci.dropped, &[]);
        assert!(got[0].text.contains("gh run rerun 4 --failed -R o/r"));
        assert!(dropped_rings(&s, "o/r", "main", &ci.dropped, &got).is_empty());
    }
}
