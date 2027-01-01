//! #2012: the writer. The coordinator tick reads how long each all-green head's checks took,
//! once per head, into its `pr.state`, and owes the repository's CI lead a tell when the fold
//! (`state/ci.rs`) says they got slower.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{Level, MsgSent, PrChecks, PrState, TellKind};
use crate::prs::OpenPr;
use crate::state::State;

/// The required check names of one branch, kept for a day.
#[derive(Serialize, Deserialize)]
struct Required {
    at: DateTime<Utc>,
    names: BTreeSet<String>,
}

const KEPT: Duration = Duration::days(1);

/// The names kept in `dir`, else asked of GitHub.
async fn required(gh: &str, dir: &Path, repo: &str, branch: &str) -> Result<BTreeSet<String>> {
    let path = dir.join("ci-required.json");
    let mut all: BTreeMap<String, Required> = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let key = format!("{}@{branch}", repo.to_ascii_lowercase());
    let now = Utc::now();
    if let Some(r) = all.get(&key).filter(|r| now - r.at < KEPT) {
        return Ok(r.names.clone());
    }
    let names = crate::red_main::required_names(gh, repo, branch).await?;
    let at = now;
    all.insert(
        key,
        Required {
            at,
            names: names.clone(),
        },
    );
    // Unsaved, it is asked again.
    if let Ok(bytes) = serde_json::to_vec(&all)
        && let Err(e) = std::fs::write(&path, bytes)
    {
        eprintln!("agent-fleet: tick: {}: {e}", path.display());
    }
    Ok(names)
}

/// One PR whose checks may be counted: open, or just ended.
pub struct Green<'a> {
    pub repo: &'a str,
    pub pr: &'a OpenPr,
}

/// Put the times of every uncounted all-green head into `writes`: into the observation of its
/// PR when the tick writes one anyway, else into one of its own. Required names that cannot be
/// read leave the head for the next tick: a time ended at the wrong check would enter the
/// baseline.
///
/// `checkouts` are this machine's, by repository. A PR into another branch than the default one,
/// a stacked PR, has no time: the required checks are those of its base, often none, so it is
/// timed over other work (#2012). With no `origin/HEAD` to say which is the default, it counts.
pub async fn attach(
    gh: &str,
    dir: &Path,
    checkouts: &BTreeMap<String, PathBuf>,
    s: &State,
    greens: &[Green<'_>],
    writes: &mut Vec<PrState>,
) {
    let mut done = BTreeSet::new();
    // The branches whose names did not read, asked once a tick.
    let mut unread = BTreeSet::new();
    for g in greens {
        let head = g.pr.head.as_str();
        let counted =
            s.ci.get(&g.repo.to_ascii_lowercase())
                .is_some_and(|h| h.counted(head));
        if head.is_empty()
            || counted
            || crate::prs::checks(g.pr) != Some(PrChecks::Pass)
            || !done.insert((g.repo.to_ascii_lowercase(), head.to_string()))
        {
            continue;
        }
        let checkout = checkouts
            .iter()
            .find(|(r, _)| r.eq_ignore_ascii_case(g.repo));
        let main = checkout.and_then(|(_, root)| crate::git::default_branch(root));
        if main.is_some_and(|main| main != g.pr.base) {
            continue;
        }
        let branch = (g.repo.to_ascii_lowercase(), g.pr.base.clone());
        if unread.contains(&branch) {
            continue;
        }
        let names = match required(gh, dir, g.repo, &g.pr.base).await {
            Ok(names) => names,
            Err(e) => {
                eprintln!(
                    "agent-fleet: tick: the required checks of {} unknown: {e:#}",
                    g.repo
                );
                unread.insert(branch);
                continue;
            }
        };
        let Some(times) = crate::prs::times(g.pr, &names) else {
            continue;
        };
        let same = |w: &&mut PrState| w.pr == g.pr.number && w.repo.eq_ignore_ascii_case(g.repo);
        if let Some(w) = writes.iter_mut().find(same) {
            w.ci = Some(times);
        } else {
            let last = s.pr_states.get(&State::verdict_key(g.repo, g.pr.number));
            let mut o = crate::tick::observe(g.repo, g.pr, last.map(|o| &o.state));
            o.ci = Some(times);
            writes.push(o);
        }
    }
}

/// An up domain lead of the repository whose domain is CI.
pub(crate) fn lead_of_ci(s: &State, repo: &str) -> Option<String> {
    let of_ci = s.roles.iter().find(|(id, r)| {
        r.level == Level::DomainLead
            && r.domain
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case("ci"))
            && s.agents.contains_key(id.as_str())
            && s.leads_repo(id, repo) != Some(false)
    });
    of_ci.map(|(id, _)| id.clone())
}

/// Who hears of slow checks: the lead of CI, else the repository's lead. Nobody else: then it is a
/// `doctor` finding only.
pub(crate) fn lead(s: &State, repo: &str, now: DateTime<Utc>) -> Option<String> {
    lead_of_ci(s, repo).or_else(|| s.repo_lead(crate::state::task_project(repo), now))
}

/// The tells one tick owes: one per slow repository, again only when it got a quarter worse.
pub fn rings(s: &State, now: DateTime<Utc>, spooled: &[MsgSent]) -> Vec<MsgSent> {
    s.ci.iter()
        .filter_map(|(repo, h)| {
            let c = h.slower(now)?;
            let reference = format!("{repo}{}", crate::state::CI_TELL);
            if !c.to_tell() || spooled.iter().any(|m| m.reference == reference) {
                return None;
            }
            let job = c.why.map_or(String::new(), |why| format!("; {why}"));
            Some(MsgSent {
                to: lead(s, repo, now)?,
                kind: TellKind::Info.wire().into(),
                reference,
                text: format!(
                    "checks take {} s, {} s before{job}; from head {}",
                    c.now,
                    c.before,
                    c.slow.head.get(..8).unwrap_or(&c.slow.head),
                ),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known};

    fn pr(head: &str, checks: &str) -> OpenPr {
        serde_json::from_str(&format!(
            r#"{{"number":2,"title":"t","headRefName":"b","headRefOid":"{head}","isDraft":false,"url":"u","mergeable":"MERGEABLE","baseRefName":"main","statusCheckRollup":{checks}}}"#
        ))
        .unwrap()
    }

    const GREEN: &str = r#"[
        {"name":"test","status":"COMPLETED","conclusion":"SUCCESS","startedAt":"2026-01-01T00:00:00Z","completedAt":"2026-01-01T00:02:00Z"},
        {"name":"slow extra","status":"COMPLETED","conclusion":"SUCCESS","startedAt":"2026-01-01T00:00:10Z","completedAt":"2026-01-01T00:30:00Z"},
        {"name":"never","status":"COMPLETED","conclusion":"SKIPPED","startedAt":"2025-12-31T00:00:00Z","completedAt":"2025-12-31T00:00:00Z"}]"#;

    fn names(n: &[&str]) -> BTreeSet<String> {
        n.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn the_time_ends_at_the_last_required_check() {
        let pr = pr("h", GREEN);
        let t = crate::prs::times(&pr, &names(&["test"])).unwrap();
        assert_eq!(t.secs, 120);
        assert_eq!(t.jobs["slow extra"], 1790);
        assert!(!t.jobs.contains_key("never"));
        assert_eq!(crate::prs::times(&pr, &names(&[])).unwrap().secs, 1800);
        assert_eq!(crate::prs::times(&pr, &names(&["gone"])), None);
    }

    /// A docs-only head skips required checks and is done in seconds: counted, it would sit in the
    /// baseline beside full runs.
    #[test]
    fn a_head_with_a_skipped_required_check_has_no_time() {
        let pr = pr("h", GREEN);
        assert_eq!(crate::prs::times(&pr, &names(&["test", "never"])), None);
        // One name in two workflows: it ran if either did.
        let twice = GREEN.replacen(r#""name":"slow extra""#, r#""name":"never""#, 1);
        let pr = self::pr("h", &twice);
        let t = crate::prs::times(&pr, &names(&["test", "never"])).unwrap();
        assert_eq!(t.secs, 1800);
    }

    fn apply(s: &mut State, by: &str, k: Known) {
        let host = Actor {
            kind: ActorKind::Host,
            id: by.into(),
        };
        s.apply(&Envelope::new(host, "p", k).into_event());
    }

    /// Two hosts watch one PR, one of which reads no times: one write each, then none.
    #[tokio::test]
    async fn a_head_is_counted_once_and_two_writers_do_not_take_turns() {
        let dir = tempfile::tempdir().unwrap();
        let kept = serde_json::json!({"o/r@main": {"at": Utc::now(), "names": ["test"]}});
        std::fs::write(dir.path().join("ci-required.json"), kept.to_string()).unwrap();
        let pr = pr("abc", GREEN);
        let mut s = State::default();
        // The one without the time first.
        let (plain, _) = crate::tick::pr_state_changes(&s, "O/r", std::slice::from_ref(&pr));
        apply(&mut s, "host:a", Known::PrState(plain[0].clone()));
        for turn in 0..2 {
            let (mut writes, _) =
                crate::tick::pr_state_changes(&s, "O/r", std::slice::from_ref(&pr));
            assert!(writes.is_empty(), "turn {turn}: {writes:?}");
            let green = [Green {
                repo: "O/r",
                pr: &pr,
            }];
            attach(
                "no-gh",
                dir.path(),
                &BTreeMap::new(),
                &s,
                &green,
                &mut writes,
            )
            .await;
            assert_eq!(writes.len(), usize::from(turn == 0), "turn {turn}");
            for w in writes {
                apply(&mut s, "host:b", Known::PrState(w));
            }
        }
        assert_eq!(s.ci["o/r"].recent.len(), 1, "keyed in lower case");
    }

    #[tokio::test]
    async fn a_stacked_pr_has_no_time_and_one_into_the_default_branch_has() {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        ] {
            assert!(
                crate::git::command(dir.path(), args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let kept = serde_json::json!({"o/r@main": {"at": Utc::now(), "names": ["test"]}});
        std::fs::write(dir.path().join("ci-required.json"), kept.to_string()).unwrap();
        let into_main = pr("abc", GREEN);
        let mut stacked = pr("def", GREEN);
        stacked.base = "below".into();
        let green = [&stacked, &into_main].map(|pr| Green { repo: "O/r", pr });
        let checkouts = BTreeMap::from([("o/r".to_string(), dir.path().to_path_buf())]);
        let mut writes = Vec::new();
        let s = State::default();
        attach("no-gh", dir.path(), &checkouts, &s, &green, &mut writes).await;
        let heads: Vec<_> = writes.iter().map(|w| w.head.as_deref()).collect();
        assert_eq!(heads, [Some("abc")]);
    }

    #[tokio::test]
    async fn names_that_cannot_be_read_are_asked_once_and_leave_the_head_for_the_next_tick() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (pr("abc", GREEN), pr("def", GREEN));
        let green = [&one, &two].map(|pr| Green { repo: "o/r", pr });
        let (gh, asked) = (dir.path().join("gh"), dir.path().join("asked"));
        let script = format!("#!/bin/sh\necho >>'{}'\nexit 1\n", asked.display());
        crate::write_script(&gh, &script);
        let mut writes = Vec::new();
        let gh = gh.display().to_string();
        let none = BTreeMap::new();
        attach(
            &gh,
            dir.path(),
            &none,
            &State::default(),
            &green,
            &mut writes,
        )
        .await;
        assert!(writes.is_empty());
        assert_eq!(std::fs::read_to_string(asked).unwrap().lines().count(), 1);
    }

    #[test]
    fn the_ci_lead_is_told_once_and_again_only_when_a_quarter_worse() {
        let mut s = State::default();
        let t = |head: u64, secs: u64| {
            Known::PrState(PrState {
                repo: "o/r".into(),
                pr: head,
                state: crate::event::PrPhase::Open,
                head: Some(format!("head{head}")),
                checks: None,
                review: None,
                mergeable: None,
                ci: Some(crate::event::CiTimes {
                    secs,
                    jobs: BTreeMap::new(),
                }),
                title: None,
            })
        };
        for i in 0..50 {
            apply(&mut s, "host:a", t(i, if i < 40 { 100 } else { 200 }));
        }
        let now = Utc::now();
        assert_eq!(rings(&s, now, &[]), [], "no lead: a finding only");
        let up = serde_json::json!({"agent": "a/ci", "host": "a", "state": "working"});
        apply(
            &mut s,
            "host:a",
            Known::AgentUp(serde_json::from_value(up).unwrap()),
        );
        let role = serde_json::json!({"agent": "a/ci", "level": "domain-lead", "domain": "ci"});
        apply(
            &mut s,
            "host:a",
            Known::AgentRole(serde_json::from_value(role).unwrap()),
        );
        let first = rings(&s, now, &[]);
        assert_eq!(first[0].to, "a/ci");
        assert_eq!(rings(&s, now, &first), [], "spooled");
        apply(&mut s, "host:a", Known::MsgSent(first[0].clone()));
        assert_eq!(rings(&s, now, &[]), []);
        for i in 50..60 {
            apply(&mut s, "host:a", t(i, 260));
        }
        assert_eq!(rings(&s, now, &[]).len(), 1);
    }
}
