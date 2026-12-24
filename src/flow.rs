//! Per-project flow (#568): how long a READY PR takes to merge, which PRs wait for a review
//! now, and how long agents held a seat while idle today. Pure, like the reducer: the log and a
//! folded state in, numbers out. A project is the PR's `owner/repo`, or the repo an agent was
//! spawned for.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{ActorKind, AgentState, Body, Event, Known};
use crate::pr_lifecycle::{PrLifecycle, ReviewState};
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

/// A READY PR with no review posted yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    pub pr: u64,
    /// `Ready` (no reviewer yet) or `InReview`.
    pub state: String,
    pub age_s: i64,
    /// Why no reviewer could be had, when the lifecycle says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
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
    /// Oldest first.
    pub waiting: Vec<Waiting>,
    /// Seconds agents of the project spent `done` or `idle` since UTC midnight.
    pub idle_seat_s: i64,
}

/// The PRs waiting for a review in `state`, per project, oldest first.
pub fn waiting(state: &State, now: DateTime<Utc>) -> BTreeMap<String, Vec<Waiting>> {
    let mut out: BTreeMap<String, Vec<Waiting>> = BTreeMap::new();
    for (key, life) in &state.prs {
        let PrLifecycle::Open(o) = life else { continue };
        let (Some(r), Some((repo, pr))) = (&o.ready, key.rsplit_once('#')) else {
            continue;
        };
        let Ok(pr) = pr.parse() else { continue };
        let (st, why) = match &o.review {
            ReviewState::Reviewed { .. } | ReviewState::NotRequired => continue,
            ReviewState::Requested { .. } | ReviewState::Running { .. } => ("InReview", None),
            ReviewState::Gone { why, .. } => ("Ready", Some(why.clone())),
            ReviewState::Due { .. } => ("Ready", None),
        };
        out.entry(repo.to_ascii_lowercase())
            .or_default()
            .push(Waiting {
                pr,
                state: st.into(),
                age_s: (now - r.at).num_seconds().max(0),
                why,
            });
    }
    for v in out.values_mut() {
        v.sort_by_key(|w| std::cmp::Reverse(w.age_s));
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
    for (repo, w) in waiting(state, now) {
        out.entry(repo).or_default().waiting = w;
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
}
