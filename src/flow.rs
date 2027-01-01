//! Per-project flow (#568): how long a READY PR takes to merge, which PRs wait for a review or
//! for their merge now, and how long agents held a seat while idle today. Pure, like the reducer: the log and a
//! folded state in, numbers out. A project is the PR's `owner/repo`, or the repo an agent was
//! spawned for.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{ActorKind, AgentState, Body, Event, Known, PrPhase};
use crate::pr_lifecycle::{OpenPr, PrLifecycle, ReviewState, VerdictState, lead_ready, same_sha};
use crate::state::State;
use crate::stats::Dist;

/// The event types `compute` reads: the hub asks the log for these and no others (#1722). A new
/// arm there adds its type here.
pub const TYPES: [&str; 6] = [
    "spawn.requested",
    "msg.sent",
    "merge.done",
    "agent.up",
    "agent.state",
    "agent.down",
];

/// The window READY→merged lead time is measured over.
pub const LEAD_WINDOW_DAYS: i64 = 7;

/// The smallest event id the fold reads: the first ULID of the lead-time window, so the hub
/// reads that range of the log, not all of it.
pub fn window_start_id(now: DateTime<Utc>) -> String {
    let from = now - Duration::days(LEAD_WINDOW_DAYS);
    ulid::Ulid::from_parts(from.timestamp_millis().max(0) as u64, 0).to_string()
}

/// A READY PR that waits: for its review, or approved for its merge (#2126).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    pub pr: u64,
    /// `Ready` (no reviewer yet), `InReview` or `Approved`.
    pub state: String,
    /// Since its newest READY, or for `Approved` since the approval.
    pub age_s: i64,
    /// Why no reviewer could be had, when the lifecycle says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The title of the task the PR belongs to; the log has no title of the PR itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The agent that told READY, or the one that took the work over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Who reviews it, or who approved it: an agent, or `GitHub` for a review only there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectFlow {
    /// First READY to `merge.done`, in minutes, for merges in the last 7 days.
    pub lead_min: Dist,
    /// READYs after the first one of the same PR, summed over those merges (fix rounds).
    pub fix_rounds: u64,
    /// The same lead time split by what happened to the author's seat between READY and the
    /// merge (#568, `[review] release`): `released` when its agent went down in between (the
    /// release at READY closes its pane and writes no event of its own), `kept` otherwise. A
    /// crash in that gap counts as released: the log cannot tell the two apart.
    #[serde(default)]
    pub lead_released_min: Dist,
    #[serde(default)]
    pub lead_kept_min: Dist,
    /// The PRs waiting for a review, oldest first.
    pub waiting: Vec<Waiting>,
    /// The PRs approved and not merged, oldest first.
    #[serde(default)]
    pub to_merge: Vec<Waiting>,
    /// Seconds agents of the project spent `done` or `idle` since UTC midnight.
    pub idle_seat_s: i64,
}

/// The PRs waiting for a review in `state`, per project, oldest first.
pub fn waiting(state: &State, now: DateTime<Utc>) -> BTreeMap<String, Vec<Waiting>> {
    let mut out = queues(state, now);
    out.retain(|_, q| !q.review.is_empty());
    out.into_iter().map(|(repo, q)| (repo, q.review)).collect()
}

#[derive(Default)]
struct Queues {
    review: Vec<Waiting>,
    merge: Vec<Waiting>,
}

/// Where an open READY PR stands. `None`: in neither list.
enum Stands<'a> {
    Review,
    /// Approved since `at`, by `by`.
    Merge {
        at: DateTime<Utc>,
        by: &'a str,
    },
}

/// The rule of both lists (#2126), at the newest READY sha. A verdict counts as approval when it
/// is the one `merge` reads: a kept `VerdictState::Ready`. GitHub's draft mark and review
/// decision count only when its `pr.state` is of that sha: an older one is about other code.
fn stands<'a>(
    state: &'a State,
    key: &str,
    o: &'a OpenPr,
    (sha_of_ready, since): (&str, DateTime<Utc>),
) -> Option<Stands<'a>> {
    let github = state
        .pr_states
        .get(key)
        .filter(|g| (g.state.head.as_deref()).is_some_and(|h| same_sha(h, sha_of_ready)));
    if github.is_some_and(|g| g.state.state == PrPhase::Draft)
        || o.changes_stand_at(Some((sha_of_ready, since)))
    {
        return None;
    }
    let decision = github.and_then(|g| g.state.review.as_deref());
    // A CHANGES of the log that a new READY answered outweighs GitHub, which keeps its
    // `changes_requested` until the reviewer looks again.
    let answered = matches!(o.verdict, VerdictState::Changes { .. });
    if decision == Some("changes_requested") && !answered {
        return None;
    }
    if let VerdictState::Ready {
        sha,
        by,
        at,
        at_head,
    } = &o.verdict
        && (same_sha(sha, sha_of_ready) || (*at > since && *at_head == Some(true)))
    {
        return Some(Stands::Merge { at: *at, by });
    }
    if let Some(g) = github
        && decision == Some("approved")
    {
        return Some(Stands::Merge {
            at: g.at,
            by: "GitHub",
        });
    }
    match &o.review {
        ReviewState::Reviewed { sha, .. } if same_sha(sha, sha_of_ready) => None,
        _ => Some(Stands::Review),
    }
}

/// The title of the task `agent` was spawned for, else of the one task it holds or finished.
fn title(state: &State, agent: &str) -> Option<String> {
    let spawned = (state.spawns.values())
        .filter(|s| s.request.agent == agent)
        .max_by_key(|s| s.since)
        .and_then(|s| {
            let r = &s.request;
            let id = match r.issue {
                Some(n) => crate::state::task_id(&r.repo, n),
                None => crate::state::task_of(s),
            };
            state.tasks.get(&id)
        });
    let only = || {
        let mut held = (state.tasks.values()).filter(|t| t.owner_or_finisher() == Some(agent));
        held.next().filter(|_| held.next().is_none())
    };
    (spawned.or_else(only))
        .map(|t| crate::event::clean_title(&t.title))
        .filter(|t| !t.trim().is_empty())
}

/// Both lists, per project, each oldest first.
fn queues(state: &State, now: DateTime<Utc>) -> BTreeMap<String, Queues> {
    let mut out: BTreeMap<String, Queues> = BTreeMap::new();
    for (key, life) in &state.prs {
        let PrLifecycle::Open(o) = life else { continue };
        // The bound implementer's READY; with none bound, a lead's or the root's (#2139).
        let ready = (o.ready.as_ref())
            .map(|r| (r.sha.as_str(), r.at, r.worker.as_str()))
            .or_else(|| lead_ready(o));
        let (Some((sha, told, worker)), Some((repo, pr))) = (ready, key.rsplit_once('#')) else {
            continue;
        };
        let Ok(pr) = pr.parse() else { continue };
        let Some(at_which) = stands(state, key, o, (sha, told)) else {
            continue;
        };
        let row = |word: &str, since: DateTime<Utc>| Waiting {
            pr,
            state: word.into(),
            age_s: (now - since).num_seconds().max(0),
            why: None,
            title: title(state, worker),
            author: Some(worker.into()),
            reviewer: None,
        };
        let q = out.entry(repo.to_ascii_lowercase()).or_default();
        match at_which {
            Stands::Merge { at, by } => q.merge.push(Waiting {
                reviewer: Some(by.into()),
                ..row("Approved", at)
            }),
            Stands::Review => {
                let named = || o.named_reviewer.as_ref().map(|n| n.reviewer.clone());
                let (word, why, reviewer) = match &o.review {
                    ReviewState::Requested { reviewer, .. }
                    | ReviewState::Running { reviewer, .. } => {
                        ("InReview", None, Some(reviewer.clone()))
                    }
                    ReviewState::Gone { why, .. } => ("Ready", Some(why.clone()), named()),
                    _ => ("Ready", None, named()),
                };
                q.review.push(Waiting {
                    why,
                    reviewer,
                    ..row(word, told)
                });
            }
        }
    }
    for q in out.values_mut() {
        for v in [&mut q.review, &mut q.merge] {
            v.sort_by_key(|w| std::cmp::Reverse(w.age_s));
        }
    }
    out
}

/// Flow per project: lead time and idle seat time from `events`, waiting PRs from `state`. Only
/// events of the last 7 days count, so a PR whose first READY or an agent whose spawn is older
/// has no lead time or project: the same result from the whole log and from its window.
pub fn compute(
    events: &[Event],
    state: &State,
    now: DateTime<Utc>,
) -> BTreeMap<String, ProjectFlow> {
    let from = now - Duration::days(LEAD_WINDOW_DAYS);
    let midnight = now.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc();
    let mut out: BTreeMap<String, ProjectFlow> = BTreeMap::new();
    // (repo, pr) -> (first READY, distinct READY shas, author, author went down since)
    type Open = (DateTime<Utc>, Vec<String>, String, bool);
    let mut ready: HashMap<(String, u64), Open> = HashMap::new();
    let mut split: BTreeMap<String, (Vec<u64>, Vec<u64>)> = BTreeMap::new();
    let mut repo_of: HashMap<&str, String> = HashMap::new();
    let mut leads: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    // agent -> (since, state) while it holds a seat
    let mut seat: HashMap<&str, (DateTime<Utc>, AgentState)> = HashMap::new();
    let mut idle_s: BTreeMap<String, i64> = BTreeMap::new();
    for e in events.iter().filter(|e| e.ts >= from) {
        let Body::Known(k) = &e.body else { continue };
        match k {
            Known::SpawnRequested(s) => {
                repo_of.insert(&s.agent, s.repo.to_ascii_lowercase());
            }
            Known::MsgSent(m)
                if e.actor.kind == ActorKind::Agent && m.kind.eq_ignore_ascii_case("READY") =>
            {
                let Some((repo, n)) = crate::state::pr::pr_of(&m.reference, &m.text) else {
                    continue;
                };
                let pr = (repo.to_ascii_lowercase(), n);
                let entry =
                    ready
                        .entry(pr)
                        .or_insert((e.ts, Vec::new(), e.actor.id.clone(), false));
                if let Some(sha) = crate::state::pr::sha_of(&m.text)
                    && !entry.1.contains(&sha)
                {
                    entry.1.push(sha);
                }
            }
            Known::MergeDone(d) => {
                let repo = d.repo.to_ascii_lowercase();
                // No commit: `merge` found the PR closed, so its wait ends uncounted.
                if let Some((at, shas, _, released)) = ready.remove(&(repo.clone(), d.pr))
                    && d.commit.is_some()
                {
                    let min = (e.ts - at).num_seconds().max(0) as u64 / 60;
                    leads.entry(repo.clone()).or_default().push(min);
                    let (rel, kept) = split.entry(repo.clone()).or_default();
                    if released { rel } else { kept }.push(min);
                    out.entry(repo).or_default().fix_rounds += shas.len().saturating_sub(1) as u64;
                }
            }
            Known::AgentUp(a) => {
                if let Some((since, st)) = seat.insert(&a.agent, (e.ts, a.state)) {
                    idle(
                        &mut idle_s,
                        &repo_of,
                        &a.agent,
                        st,
                        since,
                        e.ts,
                        midnight,
                        now,
                    );
                }
            }
            Known::AgentState(a) => {
                if let Some((since, st)) = seat.get(a.agent.as_str()).copied() {
                    idle(
                        &mut idle_s,
                        &repo_of,
                        &a.agent,
                        st,
                        since,
                        e.ts,
                        midnight,
                        now,
                    );
                    seat.insert(&a.agent, (e.ts, a.state));
                }
            }
            Known::AgentDown(a) => {
                for r in ready.values_mut().filter(|r| r.2 == a.agent) {
                    r.3 = true;
                }
                if let Some((since, st)) = seat.remove(a.agent.as_str()) {
                    idle(
                        &mut idle_s,
                        &repo_of,
                        &a.agent,
                        st,
                        since,
                        e.ts,
                        midnight,
                        now,
                    );
                }
            }
            _ => {}
        }
    }
    for (agent, (since, st)) in seat {
        idle(&mut idle_s, &repo_of, agent, st, since, now, midnight, now);
    }
    for (repo, s) in idle_s {
        out.entry(repo).or_default().idle_seat_s = s;
    }
    for (repo, v) in leads {
        out.entry(repo).or_default().lead_min = Dist::of(v);
    }
    for (repo, (rel, kept)) in split {
        let f = out.entry(repo).or_default();
        f.lead_released_min = Dist::of(rel);
        f.lead_kept_min = Dist::of(kept);
    }
    for (repo, q) in queues(state, now) {
        let f = out.entry(repo).or_default();
        f.waiting = q.review;
        f.to_merge = q.merge;
    }
    out
}

/// Adds the part of `a..b` inside today to the project's idle seat time, when `state` is idle.
#[allow(clippy::too_many_arguments)]
fn idle(
    acc: &mut BTreeMap<String, i64>,
    repo_of: &HashMap<&str, String>,
    agent: &str,
    state: AgentState,
    a: DateTime<Utc>,
    b: DateTime<Utc>,
    midnight: DateTime<Utc>,
    now: DateTime<Utc>,
) {
    let (a, b) = (a.max(midnight), b.min(now));
    if matches!(state, AgentState::Done | AgentState::Idle)
        && b > a
        && let Some(repo) = repo_of.get(agent)
    {
        *acc.entry(repo.to_string()).or_default() += (b - a).num_seconds();
    }
}

fn age(s: i64) -> String {
    match s {
        s if s < 3600 => format!("{}m", s / 60),
        s => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

/// The panel as text, one block per project.
pub fn render(flow: &BTreeMap<String, ProjectFlow>) -> String {
    use std::fmt::Write;
    let mut o = String::new();
    for (repo, f) in flow {
        let _ = writeln!(o, "== {repo}");
        if f.lead_min.n == 0 {
            let _ = writeln!(o, "READY→merged ({LEAD_WINDOW_DAYS}d): none merged");
        } else {
            let _ = writeln!(
                o,
                "READY→merged ({LEAD_WINDOW_DAYS}d): p50 {}m  p90 {}m  n={}  fix rounds {}",
                f.lead_min.p50, f.lead_min.p90, f.lead_min.n, f.fix_rounds
            );
        }
        for (name, d) in [
            ("released", &f.lead_released_min),
            ("kept", &f.lead_kept_min),
        ] {
            if d.n > 0 {
                let _ = writeln!(
                    o,
                    "  author {name}: p50 {}m  p90 {}m  n={}",
                    d.p50, d.p90, d.n
                );
            }
        }
        let _ = writeln!(
            o,
            "idle seat-hours today: {:.1}",
            f.idle_seat_s as f64 / 3600.0
        );
        if f.waiting.is_empty() {
            let _ = writeln!(o, "waiting for review: none");
        }
        for w in &f.waiting {
            let _ = writeln!(
                o,
                "waiting #{}  {}  {}{}",
                w.pr,
                w.state,
                age(w.age_s),
                w.why
                    .as_deref()
                    .map(|y| format!("  ({y})"))
                    .unwrap_or_default()
            );
        }
        for w in &f.to_merge {
            let _ = writeln!(o, "to merge #{}  {}", w.pr, age(w.age_s));
        }
        o.push('\n');
    }
    if o.is_empty() {
        o.push_str("no flow yet\n");
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const SHA1: &str = "1111111111111111111111111111111111111111";
    const SHA2: &str = "2222222222222222222222222222222222222222";

    fn at(mins: i64) -> DateTime<Utc> {
        "2026-11-20T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(mins)
    }

    fn ev(id: &str, mins: i64, actor: &str, ty: &str, data: Value) -> Event {
        let kind = actor.split(':').next().unwrap();
        serde_json::from_value(json!({
            "id": id, "v": 1, "ts": at(mins), "project": "p",
            "actor": {"kind": kind, "id": actor}, "type": ty, "data": data,
        }))
        .unwrap()
    }

    fn ready(id: &str, mins: i64, pr: u64, sha: &str) -> Event {
        ev(
            id,
            mins,
            "agent:h/s/w",
            "msg.sent",
            json!({"to": "coordinator", "kind": "READY", "ref": format!("o/r#{pr}"),
                   "text": format!("PR {pr} {sha}")}),
        )
    }

    fn merged(id: &str, mins: i64, pr: u64, sha: &str) -> Event {
        ev(
            id,
            mins,
            "host:h",
            "merge.done",
            json!({"repo": "o/r", "pr": pr, "sha": sha, "commit": "m"}),
        )
    }

    fn agent_state(id: &str, mins: i64, st: &str) -> Event {
        ev(
            id,
            mins,
            "host:h",
            "agent.state",
            json!({"agent": "agent:h/s/w", "state": st}),
        )
    }

    #[test]
    fn lead_time_runs_from_the_first_ready_and_counts_fix_rounds() {
        let log = vec![
            ready("1", 0, 5, SHA1),
            ready("2", 30, 5, SHA2),
            merged("3", 60, 5, SHA2),
            ready("4", 100, 6, SHA1),
            merged("5", 110, 6, SHA1),
            // Never READY in the log: no lead time to read.
            merged("6", 120, 7, SHA1),
        ];
        let f = compute(&log, &State::default(), at(200));
        let f = &f["o/r"];
        assert_eq!((f.lead_min.n, f.lead_min.p50, f.lead_min.max), (2, 60, 60));
        assert_eq!(f.lead_min.p90, 60);
        assert_eq!(f.fix_rounds, 1);
    }

    #[test]
    fn lead_time_splits_by_whether_the_author_went_down_before_the_merge() {
        let down = ev(
            "d",
            10,
            "host:h",
            "agent.down",
            json!({"agent": "agent:h/s/w"}),
        );
        let log = vec![
            ready("1", 0, 5, SHA1),
            down,
            merged("3", 40, 5, SHA1),
            // Merged with the author still up.
            ready("4", 100, 6, SHA1),
            merged("5", 120, 6, SHA1),
        ];
        let f = &compute(&log, &State::default(), at(200))["o/r"];
        assert_eq!((f.lead_released_min.n, f.lead_released_min.p50), (1, 40));
        assert_eq!((f.lead_kept_min.n, f.lead_kept_min.p50), (1, 20));
        assert_eq!(f.lead_min.n, 2);
    }

    #[test]
    fn a_merge_older_than_seven_days_is_left_out() {
        let log = vec![ready("1", 0, 5, SHA1), merged("2", 10, 5, SHA1)];
        let f = compute(&log, &State::default(), at(8 * 24 * 60));
        assert!(f.is_empty());
    }

    /// The hub reads only the window's id range; it must give what the whole log gives.
    #[test]
    fn the_windowed_read_equals_the_full_fold() {
        let now = at(10 * 24 * 60);
        let mut log = vec![
            // Before the window: READY, a merge and an agent's spawn.
            ready("a", 0, 1, SHA1),
            merged("b", 30, 1, SHA1),
            ready("c", 2 * 24 * 60, 2, SHA1),
            // A merge in the window whose READY is before it, and a full one.
            merged("d", 4 * 24 * 60, 2, SHA1),
            ready("e", 5 * 24 * 60, 3, SHA1),
            ready("f", 5 * 24 * 60 + 20, 3, SHA2),
            merged("g", 5 * 24 * 60 + 50, 3, SHA2),
        ];
        let store = crate::store::Store::memory().unwrap();
        for e in &mut log {
            // Ids are ULIDs of the event's own time, as the writers make them.
            e.id = ulid::Ulid::from_parts(e.ts.timestamp_millis() as u64, 7).to_string();
            store.append(e).unwrap();
        }
        let windowed = store.since_id(&window_start_id(now)).unwrap();
        assert_eq!(windowed.len(), 4, "only the window is read");
        let full = compute(&log, &State::default(), now);
        assert_eq!(compute(&windowed, &State::default(), now), full);
        assert_eq!(full["o/r"].lead_min.n, 1);
        assert_eq!(full["o/r"].fix_rounds, 1);
    }

    #[test]
    fn idle_seat_time_counts_done_and_idle_since_midnight_per_project() {
        let log = vec![
            ev(
                "1",
                -60,
                "agent:h/s/l",
                "spawn.requested",
                json!({"name": "w", "agent": "agent:h/s/w", "host": "h", "session": "s",
                       "repo": "o/r", "branch": "w", "profile": "p", "brief": "b", "why": "w"}),
            ),
            ev(
                "2",
                -60,
                "host:h",
                "agent.up",
                json!({"agent": "agent:h/s/w", "host": "h", "state": "working"}),
            ),
            agent_state("3", 0, "done"),
            agent_state("4", 30, "working"),
            agent_state("5", 60, "idle"),
        ];
        // 30 min done, then idle from minute 60 to now (minute 90): 1 h in all.
        let f = compute(&log, &State::default(), at(90));
        assert_eq!(f["o/r"].idle_seat_s, 3600);
        // At 00:30 the next day, only the 30 idle minutes since midnight are today's.
        let f = compute(&log, &State::default(), at(14 * 60 + 30));
        assert_eq!(f["o/r"].idle_seat_s, 1800);
    }

    #[test]
    fn waiting_lists_ready_and_in_review_prs_oldest_first_with_the_reason() {
        let mut s = State::default();
        let ready_at = |mins: i64| crate::pr_lifecycle::Ready {
            told: None,
            sha: SHA1.into(),
            worker: "w".into(),
            profile: None,
            repo: None,
            lead: None,
            at: at(mins),
        };
        let open = |mins: i64, review: ReviewState| {
            PrLifecycle::Open(Box::new(crate::pr_lifecycle::OpenPr {
                ready: Some(ready_at(mins)),
                review,
                ..Default::default()
            }))
        };
        s.prs.insert(
            "o/r#1".into(),
            open(
                20,
                ReviewState::Due {
                    sha: SHA1.into(),
                    worker: "w".into(),
                    since: at(20),
                },
            ),
        );
        s.prs.insert(
            "o/r#2".into(),
            open(
                0,
                ReviewState::Gone {
                    sha: SHA1.into(),
                    why: "no quota".into(),
                    at: at(5),
                },
            ),
        );
        s.prs.insert(
            "o/r#3".into(),
            open(
                10,
                ReviewState::Reviewed {
                    sha: SHA1.into(),
                    findings: 0,
                    by: "x".into(),
                    at: at(30),
                },
            ),
        );
        let w = &waiting(&s, at(60))["o/r"];
        assert_eq!(w.len(), 2);
        assert_eq!(
            (w[0].pr, w[0].age_s, w[0].why.as_deref()),
            (2, 3600, Some("no quota"))
        );
        assert_eq!((w[1].pr, w[1].state.as_str()), (1, "Ready"));
        assert!(render(&compute(&[], &s, at(60))).contains("waiting #2  Ready  1h00m  (no quota)"));
    }

    /// #1223: a repository is one project however it is spelled, and a PR `merge` found closed
    /// is no merge.
    #[test]
    fn a_closed_pr_is_no_merge_and_case_names_one_project() {
        let ready = ev(
            "r",
            1,
            "agent:h/s/a",
            "msg.sent",
            json!({"to": "agent:h/s/l", "kind": "READY", "ref": "O/R#4",
                   "text": "at 0123456789abcdef0123456789abcdef01234567"}),
        );
        let done = |commit: Option<&str>| {
            ev(
                "d",
                30,
                "host:h",
                "merge.done",
                json!({"repo": "o/r", "pr": 4, "sha": "s", "commit": commit}),
            )
        };
        let flow = |done| compute(&[ready.clone(), done], &State::default(), at(60));
        assert!(
            flow(done(None))
                .get("o/r")
                .is_none_or(|f| f.lead_min.n == 0)
        );
        assert!(
            flow(done(Some("m")))
                .get("o/r")
                .is_some_and(|f| f.lead_min.n == 1)
        );
    }

    const LEAD: &str = "agent:h/s/l";
    const WORKER: &str = "agent:h/s/w";

    /// A domain lead, then `more`, folded.
    fn folded(more: Vec<Event>) -> State {
        let role = ev(
            "role",
            -10,
            "human:x",
            "agent.role",
            json!({"agent": LEAD, "level": "domain-lead"}),
        );
        State::fold([role].iter().chain(&more))
    }

    fn verdict(mins: i64, word: &str, sha: &str) -> Event {
        ev(
            &format!("v{mins}"),
            mins,
            LEAD,
            "review.verdict",
            json!({"repo": "o/r", "pr": 5, "sha": sha, "verdict": word, "at_head": true}),
        )
    }

    fn github(mins: i64, st: &str, head: &str, review: Option<&str>) -> Event {
        let mut data = json!({"repo": "o/r", "pr": 5, "state": st, "head": head});
        if let Some(r) = review {
            data["review"] = json!(r);
        }
        ev(&format!("g{mins}"), mins, "host:h", "pr.state", data)
    }

    /// The numbers of the PRs waiting for a review, and for their merge, at minute 60.
    fn lists(events: Vec<Event>) -> (Vec<u64>, Vec<u64>) {
        let f = compute(&[], &folded(events), at(60));
        let n = |v: &[Waiting]| v.iter().map(|w| w.pr).collect();
        f.get("o/r")
            .map_or_default(|f| (n(&f.waiting), n(&f.to_merge)))
    }

    const REVIEW: (&[u64], &[u64]) = (&[5], &[]);
    const MERGE: (&[u64], &[u64]) = (&[], &[5]);
    const NEITHER: (&[u64], &[u64]) = (&[], &[]);

    #[track_caller]
    fn is(events: Vec<Event>, (review, merge): (&[u64], &[u64])) {
        assert_eq!(lists(events), (review.to_vec(), merge.to_vec()));
    }

    #[test]
    fn a_ready_alone_waits_for_a_review() {
        is(vec![ready("1", 0, 5, SHA1)], REVIEW);
    }

    /// The cause of #2126: a verdict with no `review.posted` leaves the review `Due`.
    #[test]
    fn a_ready_verdict_at_the_head_waits_for_the_merge() {
        let events = vec![ready("1", 0, 5, SHA1), verdict(10, "ready", SHA1)];
        is(events.clone(), MERGE);
        let f = compute(&[], &folded(events), at(60));
        let w = &f["o/r"].to_merge[0];
        assert_eq!((w.age_s, w.reviewer.as_deref()), (3000, Some(LEAD)));
        assert!(render(&f).contains("to merge #5  50m"));
    }

    #[test]
    fn changes_are_in_neither_list_until_a_new_ready() {
        let mut events = vec![ready("1", 0, 5, SHA1), verdict(10, "changes", SHA1)];
        is(events.clone(), NEITHER);
        events.push(ready("2", 20, 5, SHA2));
        is(events.clone(), REVIEW);
        // GitHub still says `changes_requested` at the new head: the new READY answered.
        events.push(github(21, "open", SHA2, Some("changes_requested")));
        is(events, REVIEW);
    }

    /// #2139: no implementer is bound, so the lead's READY is what is judged.
    #[test]
    fn a_leads_own_ready_is_listed_and_judged_the_same() {
        const OTHER_LEAD: &str = "agent:h/s/l2";
        let role = ev(
            "role2",
            -9,
            "human:x",
            "agent.role",
            json!({"agent": OTHER_LEAD, "level": "domain-lead"}),
        );
        let told = |id: &str, mins: i64, text: &str| {
            ev(
                id,
                mins,
                LEAD,
                "msg.sent",
                json!({"to": "coordinator", "kind": "READY", "ref": "o/r#5", "text": text}),
            )
        };
        let says = |mins: i64, word: &str, sha: &str| {
            ev(
                &format!("o{mins}"),
                mins,
                OTHER_LEAD,
                "review.verdict",
                json!({"repo": "o/r", "pr": 5, "sha": sha, "verdict": word, "at_head": true}),
            )
        };
        let mut events = vec![role, told("1", 0, SHA1)];
        is(events.clone(), REVIEW);
        let w = waiting(&folded(events.clone()), at(60))["o/r"][0].clone();
        assert_eq!(
            (w.state.as_str(), w.author.as_deref()),
            ("Ready", Some(LEAD))
        );
        events.push(says(10, "changes", SHA1));
        is(events.clone(), NEITHER);
        events.push(told("2", 20, SHA2));
        is(events.clone(), REVIEW);
        events.push(says(30, "ready", SHA2));
        is(events, MERGE);
        // No sha, nothing to judge at.
        is(vec![told("1", 0, "please look")], NEITHER);
        // A named reviewer: the row says who, and its post at the sha ends the wait.
        const NAMED: &str = "agent:h/s/n";
        let mut events = vec![
            ev(
                "role2",
                -9,
                "human:x",
                "agent.role",
                json!({"agent": OTHER_LEAD, "level": "domain-lead"}),
            ),
            told("1", 0, SHA1),
            ev(
                "n",
                1,
                OTHER_LEAD,
                "review.named",
                json!({"repo": "o/r", "pr": 5, "reviewer": NAMED}),
            ),
        ];
        let w = waiting(&folded(events.clone()), at(60))["o/r"][0].clone();
        assert_eq!(w.reviewer.as_deref(), Some(NAMED));
        events.push(ev(
            "p",
            2,
            NAMED,
            "review.posted",
            json!({"repo": "o/r", "pr": 5, "sha": SHA1, "findings": 0}),
        ));
        is(events, NEITHER);
    }

    #[test]
    fn a_lead_passing_an_implementers_ready_on_adds_no_row() {
        let passed = ev(
            "2",
            5,
            LEAD,
            "msg.sent",
            json!({"to": "coordinator", "kind": "READY", "ref": "o/r#5", "text": SHA1}),
        );
        let events = vec![ready("1", 0, 5, SHA1), passed];
        is(events.clone(), REVIEW);
        let w = waiting(&folded(events), at(60))["o/r"][0].clone();
        assert_eq!(w.author.as_deref(), Some("agent:h/s/w"));
    }

    #[test]
    fn a_draft_is_in_neither_list() {
        is(
            vec![ready("1", 0, 5, SHA1), github(1, "draft", SHA1, None)],
            NEITHER,
        );
    }

    #[test]
    fn a_closed_or_merged_pr_is_in_neither_list() {
        for st in ["closed", "merged"] {
            is(
                vec![ready("1", 0, 5, SHA1), github(1, st, SHA1, None)],
                NEITHER,
            );
        }
        is(
            vec![ready("1", 0, 5, SHA1), merged("2", 1, 5, SHA1)],
            NEITHER,
        );
    }

    #[test]
    fn a_review_on_github_alone_counts_at_its_head() {
        let at_head = |review| {
            vec![
                ready("1", 0, 5, SHA1),
                github(1, "open", SHA1, Some(review)),
            ]
        };
        is(at_head("approved"), MERGE);
        is(at_head("changes_requested"), NEITHER);
        is(at_head("review_required"), REVIEW);
    }

    /// A `pr.state` of an older head says nothing about the newest READY.
    #[test]
    fn github_of_another_head_is_not_read() {
        for (st, review) in [("draft", None), ("open", Some("approved"))] {
            is(
                vec![github(1, st, SHA1, review), ready("1", 2, 5, SHA2)],
                REVIEW,
            );
        }
    }

    #[test]
    fn a_row_has_the_tasks_title_and_else_the_author() {
        let row = |more: Vec<Event>| {
            let mut events = vec![ready("1", 0, 5, SHA1)];
            events.extend(more);
            let w = waiting(&folded(events), at(60))["o/r"][0].clone();
            (w.title, w.author)
        };
        assert_eq!(row(vec![]), (None, Some(WORKER.into())));
        let mut add = ev(
            "t",
            1,
            WORKER,
            "task.created",
            json!({"title": "Keep the basket"}),
        );
        add.task = Some("task:r/9".into());
        let mut mine = ev("a", 2, WORKER, "task.assigned", json!({"agent": WORKER}));
        mine.task = Some("task:r/9".into());
        assert_eq!(
            row(vec![add, mine]),
            (Some("Keep the basket".into()), Some(WORKER.into()))
        );
    }
}
