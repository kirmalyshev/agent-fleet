//! `dev agents` and `dev prs`: open PRs with their health (checks, mergeable), and the fleet's
//! agents working on them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::state::State;

/// An open PR, as `gh pr list --json number,title,headRefName,isDraft,url,mergeable,
/// statusCheckRollup` gives it.
#[derive(Debug, Deserialize)]
pub struct OpenPr {
    pub number: u64,
    pub title: String,
    #[serde(rename = "headRefName")]
    pub branch: String,
    #[serde(rename = "isDraft")]
    pub draft: bool,
    pub url: String,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
    #[serde(default)]
    pub mergeable: String,
    #[serde(rename = "statusCheckRollup", default)]
    pub checks: Option<Vec<Check>>,
    /// The head commit; only the coordinator tick asks for it.
    #[serde(rename = "headRefOid", default)]
    pub head: String,
    /// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED` or empty; only the tick asks for it.
    #[serde(rename = "reviewDecision", default)]
    pub review: String,
    /// The branch it merges into; only the tick asks for it.
    #[serde(rename = "baseRefName", default)]
    pub base: String,
}

/// A check run (`status`, `conclusion`) or a commit status (`state`).
#[derive(Debug, Default, Deserialize)]
pub struct Check {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
    /// A check run's name; a commit status has a `context` instead.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    context: Option<String>,
    #[serde(rename = "startedAt", default)]
    started: Option<String>,
    #[serde(rename = "completedAt", default)]
    completed: Option<String>,
}

impl Check {
    fn failed(&self) -> bool {
        matches!(
            self.conclusion.as_deref(),
            Some("FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE")
        ) || matches!(self.state.as_deref(), Some("FAILURE" | "ERROR"))
    }
}

/// The first failed check, for a tell that says which one: its name, and `cancelled` or
/// `failed`.
pub fn failing(pr: &OpenPr) -> Option<(&str, &'static str)> {
    let c = pr.checks.iter().flatten().find(|c| c.failed())?;
    let name = c
        .name
        .as_deref()
        .or(c.context.as_deref())
        .unwrap_or("a check");
    let word = if c.conclusion.as_deref() == Some("CANCELLED") {
        "cancelled"
    } else {
        "failed"
    };
    Some((name, word))
}

/// #2012: how long `pr`'s checks took: from the first one's start to the end of the last of
/// `required` (of all when none is), and each one's run. `None` when a required one did not run
/// (missing, or skipped under every entry of its name: the head did not do the work the others
/// are timed by) or a time is not said.
pub fn times(pr: &OpenPr, required: &BTreeSet<String>) -> Option<crate::event::CiTimes> {
    let at = |t: &Option<String>| {
        let t = chrono::DateTime::parse_from_rfc3339(t.as_deref()?).ok()?;
        // GitHub's zero time stands for "not yet".
        (t.timestamp() > 0).then(|| t.timestamp())
    };
    let mut start = None;
    let mut end = None;
    let mut jobs = BTreeMap::new();
    let mut missing: BTreeSet<&str> = required.iter().map(String::as_str).collect();
    for c in pr.checks.iter().flatten() {
        let Some(name) = c.name.as_deref().or(c.context.as_deref()) else {
            continue;
        };
        let counts = required.is_empty() || required.contains(name);
        if c.conclusion.as_deref() == Some("SKIPPED") {
            continue;
        }
        missing.remove(name);
        let (from, to) = (at(&c.started), at(&c.completed));
        if let Some(from) = from {
            start = Some(start.map_or(from, |s: i64| s.min(from)));
        }
        if counts {
            end = end.max(Some(to?));
        }
        if let (Some(from), Some(to)) = (from, to) {
            jobs.insert(name.to_string(), u64::try_from(to - from).unwrap_or(0));
        }
    }
    let secs = u64::try_from(end? - start?).ok()?;
    missing
        .is_empty()
        .then_some(crate::event::CiTimes { secs, jobs })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Health {
    Ok,
    /// A check still runs.
    Pending,
    /// GitHub has not worked out mergeability yet (it does on the first ask).
    Unknown,
    Failing,
    Conflict,
}

impl Health {
    fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Pending => "pending",
            Self::Unknown => "unknown",
            Self::Failing => "failing",
            Self::Conflict => "conflict",
        }
    }

    fn colour(self) -> &'static str {
        match self {
            Self::Ok => "32",
            Self::Pending | Self::Unknown => "33",
            Self::Failing | Self::Conflict => "31",
        }
    }
}

/// Conflicting, else a failed check, else a check still running, else mergeability not yet
/// known, else ok.
pub fn health(pr: &OpenPr) -> Health {
    use crate::event::PrChecks;
    if pr.mergeable == "CONFLICTING" {
        Health::Conflict
    } else if checks(pr) == Some(PrChecks::Fail) {
        Health::Failing
    } else if checks(pr) == Some(PrChecks::Pending) {
        Health::Pending
    } else if pr.mergeable == "UNKNOWN" {
        Health::Unknown
    } else {
        Health::Ok
    }
}

/// A failed check, else a check still running, else passed; `None` without checks.
pub fn checks(pr: &OpenPr) -> Option<crate::event::PrChecks> {
    use crate::event::PrChecks;
    let checks: Vec<&Check> = pr.checks.iter().flatten().collect();
    let running = |c: &&Check| {
        c.status.as_deref().is_some_and(|s| s != "COMPLETED")
            || matches!(c.state.as_deref(), Some("PENDING" | "EXPECTED"))
    };
    if checks.is_empty() {
        None
    } else if checks.iter().any(|c| c.failed()) {
        Some(PrChecks::Fail)
    } else if checks.iter().any(running) {
        Some(PrChecks::Pending)
    } else {
        Some(PrChecks::Pass)
    }
}

/// `#12 failing`, padded to `width`, in the health's colour when `colour`.
fn cell(pr: Option<&OpenPr>, width: usize, colour: bool) -> String {
    let Some(pr) = pr else {
        return format!("{:<width$}", "-");
    };
    let h = health(pr);
    let text = format!("{:<width$}", format!("#{} {}", pr.number, h.word()));
    if colour {
        format!("\x1b[{}m{text}\x1b[0m", h.colour())
    } else {
        text
    }
}

/// The open PRs of `slug` (only yours when `mine`): one `gh pr list`. `AGENT_FLEET_GH` names the
/// binary.
pub fn open_prs(slug: &str, mine: bool) -> Result<Vec<OpenPr>> {
    if crate::forge::to_ask(slug) != crate::forge::Forge::GitHub {
        return Ok(Vec::new());
    }
    let gh = crate::forge::github::bin();
    let args = [
        "pr", "list", "-R", slug, "--state", "open", "--limit", "200",
    ];
    let mut c = crate::forge::github::command(&gh, &args)?;
    c.args([
        "--json",
        "number,title,headRefName,isDraft,url,mergeable,statusCheckRollup",
    ]);
    if mine {
        c.args(["--author", "@me"]);
    }
    let out =
        crate::kill::limited_sync(c, crate::forge::github::LIMIT).context("run gh pr list")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn agent_state(s: &State, id: &str) -> String {
    s.agents
        .get(id)
        .and_then(|a| serde_json::to_value(a.state).ok())
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// `dev agents`: each agent working in a worktree of the checkout `repo` on `host`, with its
/// slot (`slots`: worktree path → slot; the main checkout is 0) and its branch's open PR.
pub fn agents(
    s: &State,
    host: &str,
    repo: &str,
    prs: &[OpenPr],
    slots: &BTreeMap<String, u32>,
    colour: bool,
) -> String {
    let mut out = format!(
        "{:<24} {:<8} {:>4} {:<28} {:<14} WORKTREE\n",
        "AGENT", "STATE", "SLOT", "BRANCH", "PR"
    );
    let mut any = false;
    for (key, ids) in crate::state::workers(s) {
        let Some(w) = s.worktrees.get(&key).map(|w| &w.state) else {
            continue;
        };
        if w.host != host || w.repo != repo {
            continue;
        }
        let slot = if w.path == repo {
            "0".into()
        } else {
            slots.get(&w.path).map_or("-".into(), u32::to_string)
        };
        let branch = w.branch.as_deref().unwrap_or("-");
        let pr = prs.iter().find(|p| Some(&p.branch) == w.branch.as_ref());
        for id in ids {
            any = true;
            out += &format!(
                "{:<24} {:<8} {slot:>4} {branch:<28} {} {}\n",
                crate::agent_id::short(&id),
                agent_state(s, &id),
                cell(pr, 14, colour),
                w.path
            );
        }
    }
    if !any {
        out += "(no agents in this repository)\n";
    }
    out
}

/// `dev prs`: per repository (`slug`, checkout, its open PRs or why they are unknown), each PR
/// with its health and the agents on it: those working in a worktree of that checkout on `host`
/// with the PR's branch, and the owners of open tasks whose url is the PR.
pub fn prs(
    s: &State,
    host: &str,
    repos: &[(String, PathBuf, Result<Vec<OpenPr>>)],
    colour: bool,
) -> String {
    let workers = crate::state::workers(s);
    let mut out = String::new();
    for (slug, dir, prs) in repos {
        let prs = match prs {
            Ok(p) if p.is_empty() => continue,
            Ok(p) => p,
            Err(e) => {
                out += &format!("{slug}\n  gh failed: {e:#}\n");
                continue;
            }
        };
        out += &format!("{slug}\n");
        let dir = dir.to_string_lossy();
        for pr in prs {
            let mut on: Vec<&str> = workers
                .iter()
                .filter(|(key, _)| {
                    s.worktrees.get(*key).is_some_and(|w| {
                        w.state.host == host
                            && w.state.repo == dir
                            && w.state.branch.as_ref() == Some(&pr.branch)
                    })
                })
                .flat_map(|(_, ids)| ids.iter().map(String::as_str))
                .collect();
            on.extend(
                s.tasks
                    .iter()
                    .filter(|(_, t)| t.url.as_ref() == Some(&pr.url))
                    .filter_map(|(id, _)| s.owner_of(id)),
            );
            on.sort_unstable();
            on.dedup();
            let on: Vec<&str> = on.into_iter().map(crate::agent_id::short).collect();
            let on = if on.is_empty() {
                "-".into()
            } else {
                on.join(",")
            };
            out += &format!(
                "  {} {:<28} {on:<20} {}\n",
                cell(Some(pr), 14, colour),
                pr.branch,
                pr.title
            );
        }
    }
    if out.is_empty() {
        out += "(no open PRs of yours)\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{AgentState, WorktreeState};
    use crate::state::{Agent, Usage, Worktree, worktree_key};
    use chrono::Utc;

    fn pr(n: u64, branch: &str, mergeable: &str, checks: &str) -> OpenPr {
        serde_json::from_str(&format!(
            r#"{{"number":{n},"title":"t{n}","headRefName":"{branch}","headRefOid":"abc","isDraft":false,
               "url":"https://github.com/o/r/pull/{n}","mergeable":"{mergeable}",
               "statusCheckRollup":{checks}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn health_reads_checks_and_mergeable() {
        let done = r#"[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"},
                       {"__typename":"StatusContext","state":"SUCCESS"}]"#;
        assert_eq!(health(&pr(1, "b", "MERGEABLE", done)), Health::Ok);
        assert_eq!(health(&pr(1, "b", "MERGEABLE", "null")), Health::Ok);
        assert_eq!(health(&pr(1, "b", "UNKNOWN", done)), Health::Unknown);
        assert_eq!(health(&pr(1, "b", "CONFLICTING", done)), Health::Conflict);
        let running = r#"[{"status":"IN_PROGRESS","conclusion":""}]"#;
        assert_eq!(health(&pr(1, "b", "MERGEABLE", running)), Health::Pending);
        let failed = r#"[{"status":"IN_PROGRESS","conclusion":""},
                         {"status":"COMPLETED","conclusion":"FAILURE"}]"#;
        assert_eq!(health(&pr(1, "b", "MERGEABLE", failed)), Health::Failing);
        let status = r#"[{"state":"ERROR"}]"#;
        assert_eq!(health(&pr(1, "b", "MERGEABLE", status)), Health::Failing);
        let c = cell(Some(&pr(7, "b", "CONFLICTING", "[]")), 14, true);
        assert_eq!(c, "\x1b[31m#7 conflict   \x1b[0m");
    }

    fn state() -> State {
        let now = Utc::now();
        let mut s = State::default();
        for (path, branch) in [("/r/main", "main"), ("/w/c-1", "c-1"), ("/x/other", "c-1")] {
            let repo = if path == "/x/other" {
                "/x/main"
            } else {
                "/r/main"
            };
            s.worktrees.insert(
                worktree_key("h", path),
                Worktree {
                    state: WorktreeState {
                        host: "h".into(),
                        path: path.into(),
                        repo: repo.into(),
                        branch: Some(branch.into()),
                        head: "abc".into(),
                        unpushed: 0,
                        dirty: 0,
                        dirty_submodules: 0,
                        files: vec![],
                        last_commit: now,
                        in_main: false,
                        herdr: true,
                    },
                    since: now,
                    orphaned: None,
                },
            );
        }
        for (name, cwd) in [
            ("c-1", "/w/c-1/src"),
            ("lead", "/r/main"),
            ("o", "/x/other"),
        ] {
            s.agents.insert(
                format!("agent:h/s/{name}"),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Working,
                    since: now,
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: Some(Usage {
                        rss_kb: None,
                        cpu_pct: None,
                        procs: None,
                        cwd: Some(cwd.into()),
                        ts: now,
                        behind: None,
                    }),
                },
            );
        }
        s
    }

    #[test]
    fn agents_of_this_repo_with_slot_branch_and_pr() {
        let s = state();
        let prs = [pr(5, "c-1", "MERGEABLE", "[]")];
        let slots = BTreeMap::from([("/w/c-1".to_string(), 3)]);
        let out = agents(&s, "h", "/r/main", &prs, &slots, false);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "{out}");
        assert!(
            lines[1].starts_with("lead") && lines[1].contains(" 0 main"),
            "{out}"
        );
        assert!(
            lines[2].starts_with("c-1")
                && lines[2].contains(" 3 c-1")
                && lines[2].contains("#5 ok"),
            "{out}"
        );
        // Another repository's agent is not listed, nor are another host's.
        assert!(!out.contains("/x/other"), "{out}");
        assert!(agents(&s, "g", "/r/main", &prs, &slots, false).contains("no agents"));
    }

    #[test]
    fn prs_name_the_agent_on_each() {
        let s = state();
        let repos = vec![
            (
                "o/r".to_string(),
                PathBuf::from("/r/main"),
                Ok(vec![
                    pr(5, "c-1", "MERGEABLE", "[]"),
                    pr(6, "nobody", "UNKNOWN", "[]"),
                ]),
            ),
            ("o/empty".to_string(), PathBuf::from("/e"), Ok(vec![])),
            (
                "o/x".to_string(),
                PathBuf::from("/x"),
                Err(anyhow::anyhow!("no gh")),
            ),
        ];
        let out = prs(&s, "h", &repos, false);
        assert!(out.contains("#5 ok") && out.contains("c-1  "), "{out}");
        assert!(out.contains("#6 unknown") && out.contains(" -  "), "{out}");
        // The other repository's agent on a branch of the same name is not this PR's.
        assert!(!out.contains(" o "), "{out}");
        assert!(!out.contains("o/empty"), "{out}");
        assert!(out.contains("o/x\n  gh failed: no gh"), "{out}");
    }
}
