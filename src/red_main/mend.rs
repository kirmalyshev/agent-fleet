//! #2775: the states of a red whose failed jobs are all Mac ones, so that the PRs behind it do not
//! wait for a Mac once its mend is in. Worked out from GitHub's runs and the merged PRs on every
//! read; nothing is kept.
//!
//! | from | to | when | merges |
//! |---|---|---|---|
//! | green | red | a job fails | only the mend |
//! | red | mended | a PR with `Fixes-main` for it merged, Linux green there or later | go on |
//! | mended | green | the jobs pass on the mend or newer ([`super::judge`]) | go on |
//! | mended | again | one of them fails at the mend or newer | only the mend |
//! | again | green | the jobs pass | only the mend, until then |
//!
//! Anything not known or not answered leaves it red.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{LISTED, Red, checks, failed, id_of, listed, lost, name_of, recipients, short, told};
use crate::event::MsgSent;
use crate::forge;

/// Mended and not proved for this long is told once.
const OVERDUE: chrono::Duration = chrono::Duration::minutes(90);

/// How many of the base's last updated closed PRs are read for a mend.
const PRS: usize = 50;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Red,
    /// The mend is in and Linux is green with it; the Mac has not said yet.
    Mended { pr: u64, since: DateTime<Utc> },
    /// A job failed again with the mend `pr` in: no second pass.
    Again { pr: u64 },
}

impl State {
    /// What [`Red::says`] adds.
    pub fn says(&self) -> String {
        match self {
            State::Red => String::new(),
            State::Mended { pr, .. } => format!("; mended by #{pr}, not proved yet"),
            State::Again { pr } => format!("; red again after the mend #{pr}: no second pass"),
        }
    }
}

/// The job that sums the Mac parts says what they say, though it runs on Linux (#2916).
pub(crate) fn on_mac(job: &Value) -> bool {
    let labels = job["labels"].as_array();
    let name = job["name"].as_str().unwrap_or_default();
    crate::release::MAC.contains(&name)
        || labels
            .into_iter()
            .flatten()
            .any(|l| l.as_str().is_some_and(|l| l.starts_with("macos")))
}

/// What [`judge`] reads.
struct Runs<'a> {
    /// The base's push runs, newest first.
    push: &'a [Value],
    /// The workflows that also check PRs.
    checks: &'a BTreeSet<&'a str>,
    jobs: &'a BTreeMap<u64, Value>,
}

impl Runs<'_> {
    fn jobs_of(&self, run: &Value) -> Option<&Vec<Value>> {
        self.jobs.get(&id_of(run)).and_then(listed)
    }

    /// The runs of `workflow`, newest first: a commit's place in it is its age.
    fn of<'a>(&'a self, workflow: &'a str) -> impl Iterator<Item = &'a Value> {
        self.push.iter().filter(move |r| name_of(r) == workflow)
    }

    /// The places where each job waited for failed, and whether all those failures were on a Mac.
    fn failures(&self, red: &Red) -> Option<BTreeMap<String, Vec<usize>>> {
        let mut out: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (at, r) in self.of(&red.workflow).enumerate() {
            if r["conclusion"] == "success" {
                break;
            }
            for j in self.jobs_of(r).into_iter().flatten() {
                let real = failed(j) && !crate::merge::never_ran(j) && !lost::is(j);
                let name = j["name"].as_str().unwrap_or_default();
                let Some(job) = red.jobs.iter().find(|n| *n == name).filter(|_| real) else {
                    continue;
                };
                if !on_mac(j) {
                    return None;
                }
                out.entry(job.clone()).or_default().push(at);
            }
        }
        (!out.is_empty() && out.len() == red.jobs.len()).then_some(out)
    }

    /// Whether every check of the commit `sha` that is not on a Mac passed. A job that waits for
    /// a Mac one is not listed until that one ends.
    fn linux_green(&self, sha: &str) -> bool {
        let mut at = self
            .push
            .iter()
            .filter(|r| r["headSha"] == sha && self.checks.contains(name_of(r)));
        at.all(|r| {
            let passed = |j: &Value| {
                matches!(
                    j["conclusion"].as_str(),
                    Some("success" | "skipped" | "neutral")
                )
            };
            r["conclusion"] == "success"
                || self.jobs_of(r).is_some_and(|all| {
                    let mut linux = all.iter().filter(|j| !on_mac(j)).peekable();
                    linux.peek().is_some() && linux.all(passed)
                })
        })
    }
}

/// A PR merged into the base that names a commit as the failure it mends.
struct Mend {
    pr: u64,
    /// Its merge commit's place among the workflow's runs.
    at: usize,
    since: DateTime<Utc>,
    named: Vec<String>,
}

fn named(body: &str) -> Vec<String> {
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("Fixes-main:"))
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| v.len() >= 7)
        .collect()
}

/// The state of `red`, whose failed jobs are all Mac ones, from the closed PRs `closed`.
fn judge(runs: &Runs, red: &Red, fails: &BTreeMap<String, Vec<usize>>, closed: &Value) -> State {
    let commits: Vec<&str> = runs
        .of(&red.workflow)
        .map(|r| r["headSha"].as_str().unwrap_or_default())
        .collect();
    let mends: Vec<Mend> = closed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let sha = p["merge_commit_sha"].as_str()?;
            Some(Mend {
                pr: p["number"].as_u64()?,
                at: commits.iter().position(|c| *c == sha)?,
                since: p["merged_at"].as_str()?.parse().ok()?,
                named: named(p["body"].as_str().unwrap_or_default()),
            })
        })
        // Named: a commit of this red, older than the merge.
        .filter(|m| {
            commits.iter().skip(m.at + 1).any(|c| {
                red.failed.iter().any(|f| f == c) && m.named.iter().any(|n| c.starts_with(n))
            })
        })
        .collect();
    // The oldest mend after which a job that had failed before it failed again.
    let again = mends.iter().filter(|m| {
        fails
            .values()
            .any(|at| at.iter().any(|p| *p > m.at) && at.iter().any(|p| *p <= m.at))
    });
    if let Some(m) = again.max_by_key(|m| m.at) {
        return State::Again { pr: m.pr };
    }
    let Some(newest) = mends.iter().min_by_key(|m| m.at) else {
        return State::Red;
    };
    // Each job has a mend that names one of its own failures, and none since the newest mend.
    let covered = fails.values().all(|at| {
        at.iter().all(|p| *p > newest.at)
            && mends.iter().any(|m| {
                at.iter()
                    .any(|p| *p > m.at && m.named.iter().any(|n| commits[*p].starts_with(n)))
            })
    });
    let proved_linux = commits[..=newest.at].iter().any(|c| runs.linux_green(c));
    if covered && proved_linux {
        State::Mended {
            pr: newest.pr,
            since: newest.since,
        }
    } else {
        State::Red
    }
}

/// Sets `mac` and `state` of each red. The closed PRs are asked for only when a red is all Mac.
pub(super) async fn mark(
    (bin, repo, branch): (&str, &str, &str),
    push: &[Value],
    checks: &BTreeSet<&str>,
    jobs: &BTreeMap<u64, Value>,
    reds: &mut [Red],
    unread: &mut Vec<String>,
) {
    let runs = Runs { push, checks, jobs };
    let mut closed: Option<Option<Value>> = None;
    for red in reds {
        let Some(fails) = runs.failures(red) else {
            continue;
        };
        red.mac = true;
        // A streak older than the list cannot be told.
        if red.green.is_none() && push.len() >= LISTED {
            continue;
        }
        if closed.is_none() {
            let asked = forge::closed_prs(bin, repo, branch, PRS).await;
            if let Err(e) = &asked {
                unread.push(format!("the merged PRs, so no red counts as mended: {e:#}"));
            }
            closed = Some(asked.ok());
        }
        if let Some(Some(closed)) = &closed {
            red.state = judge(&runs, red, &fails, closed);
        }
    }
}

/// What a tell of [`rings`] is found again by.
fn head(red: &Red) -> String {
    let first = red.failed.last().map_or("", |s| short(s));
    format!("{} (first failed at {first})", red.workflow)
}

/// The `<repo>@<branch>` of `repo` that a red was told on, for a tick that reads none now.
pub fn told_on(s: &crate::state::State, repo: &str, spooled: &[MsgSent]) -> BTreeSet<String> {
    let at = format!("{repo}@");
    let mail = s.mail.values().map(|m| &m.msg.reference);
    mail.chain(spooled.iter().map(|m| &m.reference))
        .filter(|r| r.starts_with(&at))
        .cloned()
        .collect()
}

/// Each move of a mended red, told once to whoever hears of a red: mended, overdue, red again,
/// and proved, when one told as mended is red no longer. `reds` are all that stand now.
pub fn rings(
    s: &crate::state::State,
    repo: &str,
    reference: &str,
    reds: &[Red],
    now: DateTime<Utc>,
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    const MENDED: &str = " is mended by #";
    let branch = reference.rsplit_once('@').map_or(reference, |(_, b)| b);
    let mut out = Vec::new();
    for to in recipients(s, repo) {
        let mut tell = |mark: String, text: String| {
            if !told(s, spooled, to, reference, &[&mark]) {
                out.push(checks(to, reference, text));
            }
        };
        for red in reds {
            let head = head(red);
            match red.state {
                State::Red => {}
                State::Mended { pr, since } => {
                    let mark = format!("{head}{MENDED}{pr}");
                    let text = format!("{branch}: {mark}, not proved yet: merges go on");
                    tell(mark, text);
                    if now - since >= OVERDUE {
                        let mark = format!("{head} is still not proved after #{pr}");
                        let text = format!("{branch}: {mark}, 90 minutes on: merges go on");
                        tell(mark, text);
                    }
                }
                State::Again { pr } => {
                    let mark = format!("{head} is red again after the mend #{pr}");
                    let text = format!("{branch}: {mark}: no second pass, only its mend merges");
                    tell(mark, text);
                }
            }
        }
        let mine = s
            .mail
            .values()
            .map(|m| &m.msg)
            .map(|m| (&m.to, &m.reference, &m.text));
        let waiting = spooled.iter().map(|m| (&m.to, &m.reference, &m.text));
        let mended: BTreeSet<&str> = mine
            .chain(waiting)
            .filter(|(t, r, _)| *t == to && r.eq_ignore_ascii_case(reference))
            .filter_map(|(_, _, text)| Some(text.split_once(MENDED)?.0.split_once(": ")?.1))
            .collect();
        for was in mended {
            // By the workflow: its oldest commit moves when it falls off the list read.
            let stands = |r: &Red| was.starts_with(&format!("{} (first failed", r.workflow));
            if !reds.iter().any(stands) {
                let mark = format!("{was} is no longer red");
                let text = format!("{branch}: {mark}: what was waited for is over");
                tell(mark, text);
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

    /// Today's red: `053672c9`'s Mac, the mend `dddd` merged as #9 with Linux green.
    const FIRST: &str = "053672c9aa";
    const MEND: &str = "dddddddddd";

    fn run(sha: &str, conclusion: &str, id: u64) -> Value {
        json!({"workflowName": "ci", "headSha": sha, "conclusion": conclusion, "databaseId": id})
    }

    fn job(name: &str, conclusion: &str) -> Value {
        let label = if name.starts_with("mac") {
            "macos-26"
        } else {
            "ubuntu-latest"
        };
        json!({"name": name, "conclusion": conclusion, "labels": [label], "runner_name": "r",
               "steps": [{"name": "Run tests", "conclusion": conclusion}]})
    }

    fn jobs(of: &[(&str, &str)]) -> Value {
        let of: Vec<Value> = of.iter().map(|(n, c)| job(n, c)).collect();
        json!({"total_count": of.len(), "jobs": of})
    }

    fn merged(pr: u64, sha: &str, names: &str) -> Value {
        json!({"number": pr, "merge_commit_sha": sha, "merged_at": "2026-12-27T16:40:00Z",
               "body": format!("Fix.\r\nFixes-main: {names}\r\n")})
    }

    /// A commit, its run's conclusion and its jobs.
    type Commit<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

    /// One history, newest first: each commit with its conclusion and jobs; `waiting` the jobs
    /// waited for.
    fn state(history: &[Commit], closed: &[Value], waiting: &[&str]) -> State {
        let push: Vec<Value> = history
            .iter()
            .enumerate()
            .map(|(i, (sha, c, _))| run(sha, c, (history.len() - i) as u64))
            .collect();
        let jobs: BTreeMap<u64, Value> = history
            .iter()
            .enumerate()
            .map(|(i, (_, _, of))| ((history.len() - i) as u64, jobs(of)))
            .collect();
        let checks = BTreeSet::from(["ci"]);
        let failed = history.iter().filter(|h| h.1 == "failure");
        let red = Red {
            workflow: "ci".into(),
            workflow_id: 1,
            green: Some("a".into()),
            failed: failed.map(|h| h.0.into()).collect(),
            run: 1,
            first_run: 1,
            jobs: waiting.iter().map(|j| j.to_string()).collect(),
            waiting: None,
            unsure: None,
            mac: false,
            state: State::Red,
        };
        let runs = Runs {
            push: &push,
            checks: &checks,
            jobs: &jobs,
        };
        match runs.failures(&red) {
            Some(fails) => judge(&runs, &red, &fails, &json!(closed)),
            None => State::Red,
        }
    }

    const RED: &[(&str, &str)] = &[("test", "success"), ("mac", "failure")];
    const PENDING: &[(&str, &str)] = &[("test", "success"), ("mac", "")];

    fn is_mended(s: &State, by: u64) -> bool {
        matches!(s, State::Mended { pr, .. } if *pr == by)
    }

    #[test]
    fn a_mend_with_linux_green_and_the_mac_pending_is_mended() {
        let closed = [merged(9, MEND, "053672c9")];
        let at = |mend: &'static [(&str, &str)]| {
            let history: &[Commit] = &[(MEND, "", mend), (FIRST, "failure", RED)];
            state(history, &closed, &["mac"])
        };
        assert!(is_mended(&at(PENDING), 9));
        // Linux still running, failed or cancelled: red.
        for linux in ["", "failure", "cancelled"] {
            let history: &[Commit] = &[
                (MEND, "", &[("test", linux), ("mac", "")]),
                (FIRST, "failure", RED),
            ];
            assert_eq!(state(history, &closed, &["mac"]), State::Red, "{linux}");
        }
        // A newer commit that holds the mend may show Linux green.
        let history: &[Commit] = &[
            ("eeeeeeeeee", "", PENDING),
            (MEND, "cancelled", &[("test", "cancelled")]),
            (FIRST, "failure", RED),
        ];
        assert!(is_mended(&state(history, &closed, &["mac"]), 9));
        // No mend, one that names another commit, and one merged before the failure: red.
        let history: &[Commit] = &[(MEND, "", PENDING), (FIRST, "failure", RED)];
        for closed in [vec![], vec![merged(9, MEND, "1234567")]] {
            assert_eq!(state(history, &closed, &["mac"]), State::Red);
        }
        let history: &[Commit] = &[(FIRST, "failure", RED), (MEND, "success", PENDING)];
        assert_eq!(state(history, &closed, &["mac"]), State::Red);
    }

    /// #2916: the sum runs on Linux, and a Mac part's failure fails it too.
    #[test]
    fn the_sum_of_the_mac_parts_is_a_mac_job() {
        let red: &[(&str, &str)] = &[
            ("test", "success"),
            ("mac-unit", "failure"),
            ("build-macos", "failure"),
        ];
        let pending: &[(&str, &str)] = &[("test", "success"), ("mac-unit", "")];
        let history: &[Commit] = &[(MEND, "", pending), (FIRST, "failure", red)];
        let closed = [merged(9, MEND, "053672c9")];
        let got = state(history, &closed, &["build-macos", "mac-unit"]);
        assert!(is_mended(&got, 9), "{got:?}");
    }

    #[test]
    fn a_linux_job_red_is_never_mended() {
        let both: &[(&str, &str)] = &[("test", "failure"), ("mac", "failure")];
        let history: &[Commit] = &[(MEND, "", PENDING), (FIRST, "failure", both)];
        let closed = [merged(9, MEND, "053672c9")];
        assert_eq!(state(history, &closed, &["mac", "test"]), State::Red);
    }

    #[test]
    fn the_same_job_red_again_gets_no_second_pass() {
        let mut history: Vec<Commit> = vec![(MEND, "failure", RED), (FIRST, "failure", RED)];
        let mut closed = vec![merged(9, MEND, "053672c9")];
        assert_eq!(state(&history, &closed, &["mac"]), State::Again { pr: 9 });
        // A second mend gives none either, whatever it names.
        history.insert(0, ("eeeeeeeeee", "", PENDING));
        closed.push(merged(11, "eeeeeeeeee", "dddddddd"));
        assert_eq!(state(&history, &closed, &["mac"]), State::Again { pr: 9 });
    }

    #[test]
    fn another_job_that_fails_after_the_mend_has_its_own_first_pass() {
        let other: &[(&str, &str)] = &[("mac", ""), ("mac2", "failure"), ("test", "success")];
        let history: &[Commit] = &[("eeeeeeeeee", "failure", other), (FIRST, "failure", RED)];
        let mut closed = vec![merged(9, "eeeeeeeeee", "053672c9")];
        assert_eq!(state(history, &closed, &["mac", "mac2"]), State::Red);
        let later: &[Commit] = &[
            ("ffffffffff", "", PENDING),
            ("eeeeeeeeee", "failure", other),
            (FIRST, "failure", RED),
        ];
        closed.push(merged(11, "ffffffffff", "eeeeeeee"));
        assert!(is_mended(&state(later, &closed, &["mac", "mac2"]), 11));
    }

    #[tokio::test]
    async fn a_mended_red_holds_no_merge_and_says_by_which_pr() {
        let since = "2026-12-27T16:40:00Z".parse().unwrap();
        let mut red = Red {
            workflow: "ci".into(),
            workflow_id: 1,
            green: None,
            failed: vec![FIRST.into()],
            run: 1,
            first_run: 1,
            jobs: vec!["mac".into()],
            waiting: None,
            unsure: None,
            mac: true,
            state: State::Mended { pr: 9, since },
        };
        let reds = std::slice::from_ref(&red);
        let (holds, said) = super::super::holding("/nonexistent", "o/r", "main", "x", reds).await;
        assert!(holds.is_empty(), "{holds:?}");
        assert!(said[0].contains("mended by #9, not proved"), "{said:?}");
        red.state = State::Again { pr: 9 };
        let said = red.says();
        assert!(
            said.ends_with("after the mend #9: no second pass"),
            "{said}"
        );
    }

    #[test]
    fn each_move_is_told_once_and_a_red_that_leaves_is_proved() {
        let mut s = crate::state::State::default();
        let id = "agent:h/s/root";
        let up = json!({"agent": id, "host": "host:h", "state": "idle"});
        let role = json!({"agent": id, "level": "root-coordinator"});
        for body in [
            Known::AgentUp(serde_json::from_value(up).unwrap()),
            Known::AgentRole(serde_json::from_value(role).unwrap()),
        ] {
            let by = Actor {
                kind: ActorKind::Agent,
                id: id.into(),
            };
            s.apply(&Envelope::new(by, "p", body).into_event());
        }
        let since: DateTime<Utc> = "2026-12-27T16:40:00Z".parse().unwrap();
        let mut red = Red {
            workflow: "ci".into(),
            workflow_id: 1,
            green: None,
            failed: vec![FIRST.into()],
            run: 1,
            first_run: 1,
            jobs: vec!["mac".into()],
            waiting: None,
            unsure: None,
            mac: true,
            state: State::Mended { pr: 9, since },
        };
        let on = "o/r@main";
        let tell = |reds: &[Red], minutes: i64, had: &[MsgSent]| {
            let now = since + chrono::Duration::minutes(minutes);
            rings(&s, "o/r", on, reds, now, had)
        };
        let mut had = tell(std::slice::from_ref(&red), 1, &[]);
        assert!(had[0].text.contains("is mended by #9"), "{had:?}");
        assert!(tell(std::slice::from_ref(&red), 89, &had).is_empty());
        let late = tell(std::slice::from_ref(&red), 91, &had);
        assert!(late[0].text.contains("still not proved"), "{late:?}");
        had.extend(late);
        assert!(tell(std::slice::from_ref(&red), 200, &had).is_empty());
        red.state = State::Again { pr: 9 };
        let again = tell(std::slice::from_ref(&red), 200, &had);
        assert!(again[0].text.contains("is red again"), "{again:?}");
        assert_eq!(told_on(&s, "o/r", &had), BTreeSet::from([on.to_string()]));
        let proved = tell(&[], 200, &had);
        assert!(proved[0].text.contains("is no longer red"), "{proved:?}");
        had.extend(proved);
        assert!(tell(&[], 300, &had).is_empty());
    }
}
