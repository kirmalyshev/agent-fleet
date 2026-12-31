//! A retire recommendation per agent, from what the hub already knows: RETIRE or KEEP with the
//! reasons. Pure, like `idle`: a read of the folded state, so `doctor` and a tell can say what
//! the coordinator would otherwise dig for. It only recommends; nothing here retires.
//!
//! KEEP when anything still needs the agent: it works, an open task or PR is its, its tree holds
//! unpushed or uncommitted work, a lead's tell or a held resource names it, a kept process or an
//! open ask is its. RETIRE needs proof there is nothing left: it sits not working, and its PR
//! ended, or every task it had ended. Else KEEP ("nothing says it is finished").

use chrono::{DateTime, Utc};

use crate::event::{AgentState, Level, PrPhase};
use crate::state::{State, worktree_of};

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Retire,
    Keep,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rec {
    pub verdict: Verdict,
    /// Why, as short clauses.
    pub reasons: Vec<String>,
}

impl Rec {
    pub fn text(&self) -> String {
        let v = match self.verdict {
            Verdict::Retire => "RETIRE",
            Verdict::Keep => "KEEP",
        };
        format!("{v}: {}", self.reasons.join("; "))
    }
}

/// One thing that still needs an agent, so it may not be retired.
#[derive(Debug, Clone, PartialEq)]
pub enum Keep {
    Working,
    OpenTasks(usize),
    OpenPr(String),
    BgJob,
    Unpushed(u32),
    Dirty(u32),
    UnansweredTell,
    /// A message to it, queued or rung, it has not read (#1390).
    Unread,
    OpenAsk,
    KeptProcess,
    Resource(String),
    /// Another agent's job, or a gone one's, holds or queues for it in the agent's own tree: a
    /// retire takes the tree, and stops a detached job there as a leftover (#3066).
    JobInTree(String),
    /// A standing lead, or anyone who leads an agent that is up (#201, #288).
    Lead,
    /// Tasks its own exit released and nobody has claimed since it came back (#2215).
    ReleasedByExit(usize),
    /// Somebody above it keeps it at rest on purpose, until then (`State::kept`, #2576).
    AtRest(DateTime<Utc>),
}

impl std::fmt::Display for Keep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Working => write!(f, "working"),
            Self::OpenTasks(n) => write!(f, "{n} open task(s)"),
            Self::OpenPr(k) => write!(f, "its PR {k} is open"),
            Self::BgJob => write!(f, "its background job runs"),
            Self::Unpushed(n) => write!(f, "{n} unpushed commit(s)"),
            Self::Dirty(n) => write!(f, "{n} uncommitted file(s)"),
            Self::UnansweredTell => write!(f, "its lead told it something it has not answered"),
            Self::Unread => write!(f, "a message to it is unread"),
            Self::OpenAsk => write!(f, "an ask of its is open"),
            Self::KeptProcess => write!(f, "it owns a kept process"),
            Self::Resource(r) => write!(f, "holds or queues for {r}"),
            Self::JobInTree(r) => write!(f, "another's job for {r} is in its tree"),
            Self::Lead => write!(f, "it is a lead"),
            Self::ReleasedByExit(n) => write!(f, "{n} unfinished task(s) its exit released"),
            Self::AtRest(t) => write!(f, "kept at rest until {}", t.format("%Y-%m-%dT%H:%MZ")),
        }
    }
}

/// How many unfinished tasks `id` lost by going down before the life it is in now: it is back,
/// and they are still its to claim. A task released during this life was let go on purpose.
pub(crate) fn released_by_exit(s: &State, id: &str, a: &crate::state::Agent) -> usize {
    let began = State::ulid_ts(&a.life);
    s.tasks
        .values()
        .filter(|t| !t.state().is_terminal())
        .filter(|t| t.orphan_released_at(id).is_some_and(|at| at < began))
        .count()
}

/// Everything that keeps `id` from being retired: the one list `recommend`, the `seat` finding
/// and the idle retire rules read. A rule that leaves an entry out says why where it does.
pub fn keeps(s: &State, id: &str, a: &crate::state::Agent, now: DateTime<Utc>) -> Vec<Keep> {
    let mut keep = Vec::new();
    if a.state == AgentState::Working {
        keep.push(Keep::Working);
    }
    let open_tasks = s
        .tasks
        .iter()
        .filter(|(_, t)| t.owner() == Some(id) && !t.state().is_terminal())
        .count();
    if open_tasks > 0 {
        keep.push(Keep::OpenTasks(open_tasks));
    }
    let released = released_by_exit(s, id, a);
    if released > 0 {
        keep.push(Keep::ReleasedByExit(released));
    }
    let pr = s.prs.iter().find(|(_, p)| {
        matches!(p, crate::pr_lifecycle::PrLifecycle::Open(o) if o.implementer.as_deref() == Some(id))
    });
    if let Some((k, _)) = pr {
        keep.push(Keep::OpenPr(k.clone()));
    }
    let tree = worktree_of(s, a).map(|(_, w)| &w.state);
    // No `READY`, no implementer: an open PR the tick saw at its tree's head is its all the same
    // (#1444). A reviewer's tree sits at the head of the PR it reviews, which is not its own.
    if pr.is_none()
        && let Some(t) = tree
        && let Some(sp) = crate::state::find_spawn(s, id)
        && !crate::state::made(sp)
        && let Some((k, _)) = s.pr_states.iter().find(|(_, o)| {
            matches!(o.state.state, PrPhase::Open | PrPhase::Draft)
                && o.state.repo.eq_ignore_ascii_case(&sp.request.repo)
                && o.state.head.as_deref() == Some(t.head.as_str())
        })
    {
        keep.push(Keep::OpenPr(k.clone()));
    }
    if a.bg_job {
        keep.push(Keep::BgJob);
    }
    if let Some(t) = tree {
        if t.unpushed > 0 {
            keep.push(Keep::Unpushed(t.unpushed));
        }
        if t.dirty > 0 {
            keep.push(Keep::Dirty(t.dirty));
        }
    }
    if crate::idle::waiting_ended(s, id, a, now) {
        keep.push(Keep::UnansweredTell);
    }
    if !s.unread_for(id, now).is_empty() {
        keep.push(Keep::Unread);
    }
    if s.asks.values().filter_map(|k| k.open()).any(|k| k.by == id) {
        keep.push(Keep::OpenAsk);
    }
    if s.kepts().any(|k| k.agent == id) {
        keep.push(Keep::KeptProcess);
    }
    for r in s.resources.values().filter(|r| r.host == a.host) {
        let seats = || r.holder.iter().chain(&r.waiting);
        if seats().any(|h| s.charges(id, a, h)) {
            keep.push(Keep::Resource(r.resource.clone()));
        }
        if seats().any(|h| s.others_seat_in_own_tree(id, a, h)) {
            keep.push(Keep::JobInTree(r.resource.clone()));
        }
    }
    let level = s.roles.get(id).map(|r| r.level);
    if matches!(level, Some(Level::DomainLead | Level::RootCoordinator)) || !s.led_by(id).is_empty()
    {
        keep.push(Keep::Lead);
    }
    if let Some((_, b)) = s.kept(id, now) {
        keep.push(Keep::AtRest(b.quiet_until()));
    }
    keep
}

/// The recommendation for `id`; `None` when it is not an agent.
pub fn recommend(s: &State, id: &str, now: DateTime<Utc>) -> Option<Rec> {
    let a = s.agents.get(id)?;
    let keep: Vec<String> = keeps(s, id, a, now).iter().map(Keep::to_string).collect();
    let tree = worktree_of(s, a).map(|(_, w)| &w.state);
    if !keep.is_empty() {
        return Some(Rec {
            verdict: Verdict::Keep,
            reasons: keep,
        });
    }
    // Nothing needs it. Retire only with proof the work is done.
    let mut done: Vec<String> = Vec::new();
    let mut ended = 0;
    let had_tasks = s.tasks.values().any(|t| t.owner_or_finisher() == Some(id));
    if had_tasks {
        done.push("every task of its ended".into());
        ended += 1;
    }
    if tree.is_some_and(|t| t.in_main) {
        done.push("its branch is in the default branch".into());
        ended += 1;
    }
    if ended == 0 {
        return Some(Rec {
            verdict: Verdict::Keep,
            reasons: vec!["nothing says its work is finished".into()],
        });
    }
    Some(Rec {
        verdict: Verdict::Retire,
        reasons: done,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::WorktreeState;
    use crate::state::{Agent, Usage, Worktree};

    const ID: &str = "agent:h/s/a";

    fn state(agent: AgentState, dirty: u32, unpushed: u32, in_main: bool) -> State {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            ID.into(),
            Agent {
                host: "h".into(),
                kind: None,
                pane: None,
                state: agent,
                since: now,
                worked: None,
                finished: None,
                usage: Some(Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some("/w/a".into()),
                    ts: now,
                    behind: None,
                }),
                session: String::new(),
                life: String::new(),
                bg_job: false,
            },
        );
        s.worktrees.insert(
            "h:/w/a".into(),
            Worktree {
                state: WorktreeState {
                    host: "h".into(),
                    path: "/w/a".into(),
                    repo: "/r".into(),
                    branch: Some("b".into()),
                    head: "abc".into(),
                    unpushed,
                    dirty,
                    dirty_submodules: 0,
                    files: vec![],
                    last_commit: now,
                    in_main,
                    herdr: true,
                },
                since: now,
                orphaned: None,
            },
        );
        s
    }

    /// #3066: a reviewer in its author's tree is not kept by the author's heavy job, nor said to
    /// hold it, once the job's host names the author. With no name both are, as before.
    #[test]
    fn a_heavy_job_is_charged_to_the_agent_its_host_names() {
        use crate::doctor::resource_wait;
        use crate::state::{Hold, Resource};
        let now = Utc::now();
        let mut s = state(AgentState::Idle, 0, 0, true);
        let rev = "agent:h/s/rev";
        let there = s.agents[ID].clone();
        s.agents.insert(rev.into(), there);
        s.successors.insert("agent:h/s/before".into(), ID.into());
        let seat = |by: Option<&str>, cwd: &str| Hold {
            pid: 7,
            started: None,
            cwd: Some(cwd.into()),
            scope: None,
            since: now,
            agent: by.map(Into::into),
        };
        // Who is kept, who is said to hold or wait, for a seat of `by` in `cwd`.
        let charged = |by: Option<&str>, cwd: &str, waits: bool| {
            let mut s = s.clone();
            let (holder, waiting) = match waits {
                true => (None, vec![seat(by, cwd)]),
                false => (Some(seat(by, cwd)), vec![]),
            };
            let r = Resource {
                host: "h".into(),
                resource: "heavy".into(),
                holder,
                waiting,
            };
            s.resources.insert("h:heavy".into(), r);
            [ID, rev].map(|id| {
                let a = &s.agents[id];
                let kept = keeps(&s, id, a, now)
                    .iter()
                    .any(|k| matches!(k, Keep::Resource(_)));
                assert_eq!(kept, resource_wait(&s, id, a).is_some(), "{id}: one answer");
                kept
            })
        };
        for waits in [false, true] {
            assert_eq!(charged(None, "/w/a/x", waits), [true, true], "as before");
            assert_eq!(charged(Some(ID), "/w/a", waits), [true, false]);
            assert_eq!(charged(Some(rev), "/w/a", waits), [false, true]);
            assert_eq!(charged(Some(rev), "/elsewhere", waits), [false, true]);
            let before = charged(Some("agent:h/s/before"), "/w/a", waits);
            assert_eq!(
                before,
                [true, false],
                "a predecessor's job is its successor's"
            );
            let gone = charged(Some("agent:h/s/gone"), "/w/a", waits);
            assert_eq!(gone, [false, false], "nobody else is charged");
            assert_eq!(charged(None, "/w/ab", waits), [false, false]);
        }
    }

    /// #3066: another's job in an agent's own tree keeps the agent, for its retire would take the
    /// tree. A reviewer that borrows the tree, or an agent in place, takes none and may go.
    #[test]
    fn a_job_of_another_in_its_own_tree_keeps_an_agent() {
        use crate::state::{Hold, MADE, Resource};
        let now = Utc::now();
        // `by`'s job stands in `cwd`; `spawn` is what the request of ID's spawn adds.
        let kept = |by: &str, cwd: &str, waits: bool, spawn: Option<serde_json::Value>| {
            let mut s = state(AgentState::Idle, 0, 0, true);
            if let Some(more) = spawn {
                let mut req = serde_json::json!({
                    "name": "a", "agent": ID, "host": "h", "session": "s", "repo": "o/r",
                    "branch": "b", "profile": "p", "brief": "", "why": "t"
                });
                let more = more.as_object().unwrap().clone();
                req.as_object_mut().unwrap().extend(more);
                let req = serde_json::from_value(req).unwrap();
                let sp = crate::state::Spawn::requested(req, "host:h".into(), "e".into(), now);
                s.spawns.insert("e".into(), sp);
            }
            let seat = Hold {
                pid: 7,
                started: None,
                cwd: Some(cwd.into()),
                scope: None,
                since: now,
                agent: Some(by.into()),
            };
            let (holder, waiting) = match waits {
                true => (None, vec![seat]),
                false => (Some(seat), vec![]),
            };
            let r = Resource {
                host: "h".into(),
                resource: "heavy".into(),
                holder,
                waiting,
            };
            s.resources.insert("h:heavy".into(), r);
            let all = keeps(&s, ID, &s.agents[ID], now);
            assert!(!all.contains(&Keep::Resource("heavy".into())) || by == ID);
            all.contains(&Keep::JobInTree("heavy".into()))
        };
        let gone = "agent:h/s/gone";
        for waits in [false, true] {
            assert!(kept(gone, "/w/a/x", waits, None));
            assert!(kept(gone, "/w/a", waits, Some(serde_json::json!({}))));
            assert!(!kept(ID, "/w/a", waits, None), "its own is charged to it");
            assert!(!kept(gone, "/w/ab", waits, None), "beside its tree");
            let borrows = serde_json::json!({
                "worktree": "/w/a", "why": format!("x READY o/r#1 at {}; {MADE}", "a".repeat(40))
            });
            assert!(!kept(gone, "/w/a", waits, Some(borrows)), "a borrowed tree");
            let in_place = serde_json::json!({ "in_place": true });
            assert!(!kept(gone, "/w/a", waits, Some(in_place)), "in place");
        }
    }

    /// #1444: no `READY` ever named it the implementer, and an open or draft PR of its
    /// repository has its tree's head.
    #[test]
    fn an_open_pr_at_its_trees_head_keeps_it_with_no_ready_sent() {
        use crate::event::PrPhase;
        let mut s = state(AgentState::Idle, 0, 0, true);
        let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": ID, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "", "why": "t"
        }))
        .unwrap();
        let spawn =
            crate::state::Spawn::requested(req, "agent:h/s/l".into(), "p".into(), Utc::now());
        s.spawns.insert("e".into(), spawn);
        let head = s.worktrees.values().next().unwrap().state.head.clone();
        let observed = |s: &mut State, phase| {
            let state = serde_json::from_value(serde_json::json!({
                "repo": "O/R", "pr": 7, "state": phase, "head": head
            }))
            .unwrap();
            s.pr_states.insert(
                "o/r#7".into(),
                crate::state::PrObserved {
                    state,
                    by: "host:h".into(),
                    at: Utc::now(),
                },
            );
        };
        for phase in [PrPhase::Open, PrPhase::Draft] {
            observed(&mut s, phase);
            let got = keeps(&s, ID, &s.agents[ID], Utc::now());
            assert_eq!(got, [Keep::OpenPr("o/r#7".into())], "{phase:?}");
        }
        for phase in [PrPhase::Merged, PrPhase::Closed] {
            observed(&mut s, phase);
            assert!(
                keeps(&s, ID, &s.agents[ID], Utc::now()).is_empty(),
                "{phase:?}"
            );
        }
    }

    #[test]
    fn a_merged_idle_agent_is_retired() {
        let s = state(AgentState::Idle, 0, 0, true);
        let r = recommend(&s, ID, Utc::now()).unwrap();
        assert_eq!(r.verdict, Verdict::Retire, "{r:?}");
        assert!(r.text().starts_with("RETIRE: "));
    }

    #[test]
    fn work_in_the_tree_or_a_working_agent_is_kept() {
        let now = Utc::now();
        let r = recommend(&state(AgentState::Idle, 187, 0, false), ID, now).unwrap();
        assert_eq!(r.verdict, Verdict::Keep);
        assert!(r.text().contains("187 uncommitted"), "{}", r.text());
        let r = recommend(&state(AgentState::Idle, 0, 2, true), ID, now).unwrap();
        assert_eq!(r.verdict, Verdict::Keep, "unpushed beats in_main");
        let r = recommend(&state(AgentState::Working, 0, 0, true), ID, now).unwrap();
        assert_eq!(r.verdict, Verdict::Keep);
    }

    #[test]
    fn no_proof_of_finished_work_is_keep() {
        let s = state(AgentState::Idle, 0, 0, false);
        let r = recommend(&s, ID, Utc::now()).unwrap();
        assert_eq!(r.verdict, Verdict::Keep);
        assert_eq!(recommend(&s, "agent:h/s/none", Utc::now()), None);
    }

    /// #1221: a background job, and the lead role, keep an agent in every reader of `keeps`.
    #[test]
    fn a_background_job_or_a_lead_role_keeps_the_agent() {
        let now = Utc::now();
        let mut s = state(AgentState::Done, 0, 0, true);
        assert_eq!(recommend(&s, ID, now).unwrap().verdict, Verdict::Retire);
        let mut a = s.agents[ID].clone();
        a.bg_job = true;
        s.agents.insert(ID.into(), a.clone());
        assert_eq!(keeps(&s, ID, &a, now), [Keep::BgJob]);
        assert_eq!(
            crate::idle::ended_keeps(&s, ID, &a, now, None),
            [Keep::BgJob]
        );
        a.bg_job = false;
        s.roles.insert(
            ID.into(),
            serde_json::from_value(serde_json::json!({
                "level": "domain-lead", "by": ID, "since": now
            }))
            .unwrap(),
        );
        assert_eq!(keeps(&s, ID, &a, now), [Keep::Lead]);
    }

    /// #2215: folded from events, so the release is the one an `agent.down` really makes.
    #[test]
    fn a_task_its_exit_released_keeps_the_agent_that_came_back() {
        use crate::event::{Actor, ActorKind, Envelope, Known};
        use serde_json::json;
        const TASK: &str = "task:o/r/1";
        let start = Utc::now() - chrono::Duration::hours(2);
        let ev = |min: i64, by: &str, task: Option<&str>, kind: &str, data: serde_json::Value| {
            let body: Known =
                serde_json::from_value(json!({ "type": kind, "data": data })).unwrap();
            let actor = Actor {
                kind: ActorKind::Agent,
                id: by.into(),
            };
            let mut e = Envelope::new(actor, "o/r", body).into_event();
            e.ts = start + chrono::Duration::minutes(min);
            e.id = ulid::Ulid::from_parts(e.ts.timestamp_millis() as u64, min as u128).to_string();
            e.task = task.map(Into::into);
            e
        };
        let up = |min| {
            let data = json!({ "agent": ID, "host": "h", "kind": "claude", "state": "idle" });
            ev(min, "host:h", None, "agent.up", data)
        };
        let assign = |min| ev(min, ID, Some(TASK), "task.assigned", json!({ "agent": ID }));
        let exit = |s: &mut State, min| {
            let session = s.agents[ID].session.clone();
            let data = json!({ "agent": ID, "session": session, "reason": "agent left the pane" });
            s.apply(&ev(min, "host:h", None, "agent.down", data));
        };
        let kept = |s: &State| {
            let now = Utc::now();
            let a = &s.agents[ID];
            let both = (
                keeps(s, ID, a, now),
                crate::idle::ended_keeps(s, ID, a, now, None),
            );
            assert_eq!(both.0, both.1);
            both.0
        };

        let mut s = State::default();
        s.apply(&up(0));
        s.apply(&assign(1));
        exit(&mut s, 2);
        s.apply(&up(3));
        assert_eq!(kept(&s), [Keep::ReleasedByExit(1)]);
        // Another agent's orphan says nothing of this one.
        let a = s.agents[ID].clone();
        s.agents.insert("agent:h/s/b".into(), a.clone());
        assert_eq!(released_by_exit(&s, "agent:h/s/b", &a), 0);

        // Claimed again, then finished: retired as before.
        s.apply(&assign(4));
        assert_eq!(kept(&s), [Keep::OpenTasks(1), Keep::UnansweredTell]);
        let done = json!({ "state": "completed" });
        let mut finished = ev(5, ID, Some(TASK), "task.state", done);
        finished.re = s.tasks[TASK].attempt().map(Into::into);
        s.apply(&finished);
        // A turn after the assignment, which counted as waiting work until then.
        for (min, state) in [(6, "working"), (7, "idle")] {
            let session = s.agents[ID].session.clone();
            let data = json!({ "agent": ID, "session": session, "state": state });
            s.apply(&ev(min, "host:h", None, "agent.state", data));
        }
        assert_eq!(kept(&s), []);

        // Let go while up: no reason to keep it.
        let mut s = State::default();
        s.apply(&up(0));
        s.apply(&assign(1));
        let mut release = ev(2, ID, Some(TASK), "task.unassigned", json!({}));
        release.re = s.tasks[TASK].attempt().map(Into::into);
        s.apply(&release);
        assert!(s.tasks[TASK].orphan_released_at(ID).is_some(), "released");
        assert_eq!(kept(&s), []);
    }
}
