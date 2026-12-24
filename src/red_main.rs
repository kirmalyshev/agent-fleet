//! Whether CI on a base branch is red (#1433). PRs take their macOS check after the merge,
//! so a red branch is told to the leads and the coordinator, and `agent-fleet merge` takes only
//! its fix. Read from GitHub each time: nothing is stored. A failed job is cleared by the same
//! job passing on a newer commit, or by a whole green run.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::event::{Level, MsgSent};

/// One workflow with a failure on the branch that no newer commit has passed.
#[derive(Debug, PartialEq)]
pub struct Red {
    pub workflow: String,
    /// The newest green run's commit; `None` when none of the runs read is green.
    pub green: Option<String>,
    /// The commits whose failure still stands, newest first; never empty.
    pub failed: Vec<String>,
    /// The newest of those runs.
    pub run: u64,
    /// The jobs waited for. Empty: a run whose failed jobs are not known, so only a whole green
    /// run clears it.
    pub jobs: Vec<String>,
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

impl Red {
    /// What failed, what is waited for and since when; `told` finds an episode again by
    /// `first` and `since`.
    pub fn says(&self) -> String {
        let waits = match self.jobs.as_slice() {
            [] => "a green run".to_string(),
            jobs => format!("job `{}` to pass", jobs.join("`, `")),
        };
        format!(
            "{} failed at {}, waiting for {waits}, {}, {}",
            self.workflow,
            short(&self.failed[0]),
            self.first(),
            self.since()
        )
    }

    fn first(&self) -> String {
        let oldest = self.failed.last().map_or("", |s| short(s));
        format!("first failed at {oldest}")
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

/// The jobs of one run, when all of them are listed.
fn listed(v: &Value) -> Option<&Vec<Value>> {
    let jobs = v["jobs"].as_array()?;
    (v["total_count"].as_u64() == Some(jobs.len() as u64)).then_some(jobs)
}

fn name_of(run: &Value) -> &str {
    run["workflowName"].as_str().unwrap_or_default()
}

fn id_of(run: &Value) -> u64 {
    run["databaseId"].as_u64().unwrap_or_default()
}

/// The workflow's runs newer than its newest green one, newest first, and that one's commit.
fn since_green<'a>(push: &'a [Value], workflow: &str) -> (Vec<&'a Value>, Option<String>) {
    let mut newer = Vec::new();
    for r in push.iter().filter(|r| name_of(r) == workflow) {
        if r["conclusion"] == "success" {
            return (newer, r["headSha"].as_str().map(String::from));
        }
        newer.push(r);
    }
    (newer, None)
}

/// `push` is the branch's push runs, newest first; `pulls` some `pull_request` runs; `jobs` what
/// could be read of the runs' jobs (`GET repos/<repo>/actions/runs/<id>/jobs`), by run. Only a
/// workflow that also checks PRs counts: a failed deploy does not stop merges.
///
/// A job that failed stands until the job of that name passed in a newer run, which may still be
/// going; cancelled, skipped or running proves nothing either way. A failed run whose jobs do
/// not say what failed stands until a whole run is green.
pub fn judge(push: &Value, pulls: &Value, jobs: &BTreeMap<u64, Value>) -> Vec<Red> {
    let list = |v: &'_ Value| v.as_array().cloned().unwrap_or_default();
    let checks_prs: BTreeSet<String> = list(pulls).iter().map(|r| name_of(r).to_string()).collect();
    let runs = list(push);
    let mut out = Vec::new();
    for workflow in checks_prs {
        let (newer, green) = since_green(&runs, &workflow);
        let mut passed = BTreeSet::new();
        let mut owed = BTreeSet::new();
        let mut unknown = false;
        let mut stands = Vec::new();
        let mut run = 0;
        for r in newer {
            let found = jobs.get(&id_of(r));
            let all = found.and_then(listed);
            let name = |j: &Value| j["name"].as_str().unwrap_or_default().to_string();
            let bad: Vec<String> = all
                .into_iter()
                .flatten()
                .filter(|j| failed(j) && !crate::merge::never_ran(j))
                .map(name)
                .collect();
            let still: Vec<&String> = bad.iter().filter(|j| !passed.contains(*j)).collect();
            // A run that failed with nothing to say what did: as if it could not be read.
            let dark = failed(r) && bad.is_empty() && !found.is_some_and(no_job_failed);
            if dark || !still.is_empty() {
                if stands.is_empty() {
                    run = id_of(r);
                }
                stands.push(r["headSha"].as_str().unwrap_or_default().to_string());
            }
            unknown |= dark;
            owed.extend(still.into_iter().cloned());
            passed.extend(
                all.into_iter()
                    .flatten()
                    .filter(|j| j["conclusion"] == "success")
                    .map(name),
            );
        }
        if !stands.is_empty() {
            out.push(Red {
                workflow,
                green,
                failed: stands,
                run,
                jobs: if unknown {
                    Vec::new()
                } else {
                    owed.into_iter().collect()
                },
            });
        }
    }
    out
}

/// Whether `branch` requires any status check, by its protection or a ruleset.
async fn requires_checks(bin: &str, repo: &str, branch: &str) -> Result<bool> {
    let json = |out: String| serde_json::from_str::<Value>(&out).context("gh api: bad JSON");
    let at = format!("repos/{repo}/branches/{branch}");
    let v = json(crate::gh::text(bin, &["api", &at]).await?)?;
    let p = &v["protection"]["required_status_checks"];
    let listed = |k: &str| p[k].as_array().is_some_and(|a| !a.is_empty());
    if p["enforcement_level"] != "off" && (listed("contexts") || listed("checks")) {
        return Ok(true);
    }
    let at = format!("repos/{repo}/rules/branches/{branch}");
    match crate::gh::text(bin, &["api", &at]).await {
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
/// a workflow with a failed run since its last green one, and then of every run since: a
/// running or cancelled run may hold the pass, or the next failure. Jobs that cannot be read
/// leave a failed run failed.
pub async fn read(bin: &str, repo: &str, branch: &str) -> Result<Ci> {
    let runs = |args: &'static [&'static str], extra: Vec<String>| async move {
        let mut all = vec!["run", "list", "-R", repo, "--limit", "50"];
        all.extend(args);
        all.extend(extra.iter().map(String::as_str));
        let out = crate::gh::text(bin, &all).await?;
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
    let runs = push.as_array().map(Vec::as_slice).unwrap_or_default();
    let checks_prs: BTreeSet<&str> = pulls
        .as_array()
        .into_iter()
        .flatten()
        .map(name_of)
        .collect();
    let mut dropped = Vec::new();
    let mut jobs = BTreeMap::new();
    for workflow in checks_prs {
        let (newer, _) = since_green(runs, workflow);
        if !newer.iter().any(|r| failed(r)) {
            continue;
        }
        let mut decided = false;
        for r in newer {
            let run = id_of(r);
            let path = format!("repos/{repo}/actions/runs/{run}/jobs?per_page=100");
            let found = crate::gh::text(bin, &["api", &path]).await.ok();
            let found = found.and_then(|o| serde_json::from_str::<Value>(&o).ok());
            if failed(r) && !decided {
                match found.as_ref().filter(|j| no_job_failed(j)) {
                    // A re-run would help a cancelled job, not a refused one: only it is told.
                    Some(j) => {
                        let cancelled =
                            |a: &Vec<Value>| a.iter().any(crate::merge::cancelled_unrun);
                        if j["jobs"].as_array().is_some_and(cancelled) {
                            dropped.push(Dropped {
                                workflow: workflow.to_string(),
                                sha: r["headSha"].as_str().unwrap_or_default().to_string(),
                                run,
                            });
                        }
                    }
                    None => decided = true,
                }
            }
            if let Some(j) = found {
                jobs.insert(run, j);
            }
        }
    }
    Ok(Ci {
        red: judge(&push, &pulls, &jobs),
        dropped,
    })
}

/// What CI says of `repo`'s default branch, with its name; nothing for a repository whose
/// effective `[merge]` (`machine` is this machine's) has no gate, as `agent-fleet merge` judges.
pub async fn read_gated(
    bin: &str,
    repo: &str,
    machine: &crate::fleet_config::MergeConfig,
) -> Result<Option<(String, Ci)>> {
    let path = format!("repos/{repo}");
    let branch = crate::gh::text(bin, &["api", &path, "--jq", ".default_branch"]).await?;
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
        let workflow = format!(" {} failed at ", red.workflow);
        let (first, since) = (red.first(), red.since());
        for to in &to {
            if !told(s, spooled, to, &reference, &[&workflow, &first, &since]) {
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
        let red = |push: Value| judge(&push, &pulls(), &BTreeMap::new());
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
                jobs: Vec::new(),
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
            jobs: vec!["test".into()],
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
        // A job can clear a failure with no green run between: the next one is told again.
        let mut next = reds();
        next[0].failed = vec!["ffffffffff".into()];
        assert_eq!(
            rings(&s, "o/r", "main", &next, &got).len(),
            2,
            "after a job passed"
        );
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
        let gated = crate::fleet_config::MergeConfig {
            gate: Some("gate.sh".into()),
            ..Default::default()
        };
        let open = crate::fleet_config::MergeConfig::default();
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

    /// A run's jobs as `name`, `conclusion` pairs; each ran a step.
    fn ran(of: &[(&str, &str)]) -> Value {
        let of: Vec<Value> = of
            .iter()
            .map(|(name, c)| {
                let steps = json!([{"name": "Run tests", "conclusion": c}]);
                json!({"name": name, "conclusion": c, "runner_name": "r", "steps": steps})
            })
            .collect();
        jobs(&of)
    }

    /// The verdict on runs listed newest first as `conclusion`, `sha`, jobs.
    fn judged(runs: &[(&str, &str, Option<Value>)]) -> Vec<Red> {
        let mut push = Vec::new();
        let mut jobs = BTreeMap::new();
        for (i, (conclusion, sha, of)) in runs.iter().enumerate() {
            let id = (runs.len() - i) as u64;
            push.push(run("ci", conclusion, sha, id));
            jobs.extend(of.clone().map(|j| (id, j)));
        }
        judge(&json!(push), &pulls(), &jobs)
    }

    #[test]
    fn a_failed_job_stands_until_that_job_passed_on_a_newer_commit() {
        let test_red = || ran(&[("test", "failure"), ("mac", "success")]);
        let both_red = || ran(&[("test", "failure"), ("mac", "failure")]);
        let waits = |runs: &[(&str, &str, Option<Value>)]| {
            let red = judged(runs);
            red.first().map(|r| (r.failed[0].clone(), r.jobs.join(",")))
        };
        let at = |sha: &str, jobs: &str| Some((sha.to_string(), jobs.to_string()));

        // Passed at B while B's Mac job is still going.
        let going = ran(&[("test", "success"), ("mac", "")]);
        let got = waits(&[("", "b", Some(going)), ("failure", "a", Some(test_red()))]);
        assert_eq!(got, None);
        // B fails a job of its own, running or finished.
        for conclusion in ["", "failure", "cancelled"] {
            let b = ran(&[("test", "success"), ("mac", "failure")]);
            let got = waits(&[
                (conclusion, "b", Some(b)),
                ("failure", "a", Some(test_red())),
            ]);
            assert_eq!(got, at("b", "mac"), "{conclusion}");
        }
        // Cancelled, skipped, running and absent prove nothing.
        for other in ["cancelled", "skipped", "", "neutral"] {
            let b = ran(&[("test", other)]);
            let got = waits(&[("", "b", Some(b)), ("failure", "a", Some(test_red()))]);
            assert_eq!(got, at("a", "test"), "{other}");
        }
        let got = waits(&[("", "b", None), ("failure", "a", Some(test_red()))]);
        assert_eq!(got, at("a", "test"));
        // A pass older than the failure does not count.
        let fine = ran(&[("test", "success")]);
        let got = waits(&[
            ("failure", "b", Some(test_red())),
            ("cancelled", "a", Some(fine)),
        ]);
        assert_eq!(got, at("b", "test"));
        // Every failed job must have passed: one is not enough, two runs may share the work.
        let b = ran(&[("test", "success"), ("mac", "")]);
        let got = waits(&[
            ("", "b", Some(b.clone())),
            ("failure", "a", Some(both_red())),
        ]);
        assert_eq!(got, at("a", "mac"));
        let c = ran(&[("test", ""), ("mac", "success")]);
        let got = waits(&[
            ("", "c", Some(c)),
            ("", "b", Some(b)),
            ("failure", "a", Some(both_red())),
        ]);
        assert_eq!(got, None);
        // An older failed Mac job is still owed after a newer run failed elsewhere.
        let older = ran(&[("test", "success"), ("mac", "failure")]);
        let newer = ran(&[("test", "failure"), ("mac", "cancelled")]);
        let fixed = ran(&[("test", "success")]);
        let red = judged(&[
            ("", "c", Some(fixed)),
            ("failure", "b", Some(newer)),
            ("failure", "a", Some(older)),
        ]);
        assert_eq!(red[0].failed, ["a"]);
        assert_eq!(red[0].run, 1);
        assert_eq!(red[0].jobs, ["mac"]);
        assert!(red[0].says().contains("waiting for job `mac` to pass"));
    }

    #[test]
    fn a_failure_that_cannot_be_read_waits_for_a_green_run() {
        let passed = || ran(&[("test", "success"), ("mac", "success")]);
        let cut = json!({"total_count": 2, "jobs": [{"name": "test", "conclusion": "failure"}]});
        // Cancelled after a step ran: the run failed, no job of it says why.
        let odd = jobs(&[job("cancelled", &["success"])]);
        for (why, of) in [
            ("unread", None),
            ("cut short", Some(cut)),
            ("none failed", Some(odd)),
        ] {
            let red = judged(&[("", "b", Some(passed())), ("failure", "a", of)]);
            assert_eq!(red[0].failed, ["a"], "{why}");
            assert!(red[0].jobs.is_empty(), "{why}");
            assert!(red[0].says().contains("waiting for a green run"), "{why}");
        }
        let green = judged(&[("success", "b", None), ("failure", "a", None)]);
        assert!(green.is_empty());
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
