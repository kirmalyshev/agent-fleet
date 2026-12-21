//! A retire recommendation per agent, from what the hub already knows: RETIRE or KEEP with the
//! reasons. Pure, like `idle`: a read of the folded state, so `doctor` and a tell can say what
//! the coordinator would otherwise dig for. It only recommends; nothing here retires.
//!
//! KEEP when anything still needs the agent: it works, an open task or PR is its, its tree holds
//! unpushed or uncommitted work, a lead's tell or a held resource names it, a kept process or an
//! open ask is its. RETIRE needs proof there is nothing left: it sits not working, and its PR
//! ended, or every task it had ended. Else KEEP ("nothing says it is finished").

use chrono::{DateTime, Utc};

use crate::event::{AgentState, Level};
use crate::state::State;
use crate::state::worktree_of;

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
    /// The agent's profile when it idles on a seat that spawns queued behind a cap wait for.
    pub seat: Option<String>,
}

impl Rec {
    pub fn text(&self) -> String {
        let v = match self.verdict {
            Verdict::Retire => "RETIRE",
            Verdict::Keep => "KEEP",
        };
        let mut t = format!("{v}: {}", self.reasons.join("; "));
        if let Some(p) = &self.seat {
            t += &format!("; holds a {p} seat while a spawn queues for one");
        }
        t
    }
}

/// Queued spawns still waiting that were refused for `profile` being at its cap.
fn seat_wanted(s: &State, profile: &str) -> bool {
    let needle = format!("{profile} at cap");
    s.queued
        .values()
        .any(|q| q.phase.open() && q.request.reason.contains(&needle))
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
    OpenAsk,
    KeptProcess,
    Resource(String),
    /// A standing lead, or anyone who leads an agent that is up (#201, #288).
    Lead,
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
            Self::OpenAsk => write!(f, "an ask of its is open"),
            Self::KeptProcess => write!(f, "it owns a kept process"),
            Self::Resource(r) => write!(f, "holds or queues for {r}"),
            Self::Lead => write!(f, "it is a lead"),
        }
    }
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
    let pr = s.prs.iter().find(|(_, p)| {
        matches!(p, crate::pr_lifecycle::PrLifecycle::Open(o) if o.implementer.as_deref() == Some(id))
    });
    if let Some((k, _)) = pr {
        keep.push(Keep::OpenPr(k.clone()));
    }
    if a.bg_job {
        keep.push(Keep::BgJob);
    }
    let tree = worktree_of(s, a).map(|(_, w)| &w.state);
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
    if s.asks.values().filter_map(|k| k.open()).any(|k| k.by == id) {
        keep.push(Keep::OpenAsk);
    }
    if s.kepts().any(|k| k.agent == id) {
        keep.push(Keep::KeptProcess);
    }
    if let Some(t) = tree {
        for r in s.resources.values().filter(|r| r.host == a.host) {
            let in_tree = |h: &crate::state::Hold| {
                h.cwd
                    .as_deref()
                    .is_some_and(|c| c == t.path || c.starts_with(&format!("{}/", t.path)))
            };
            if r.holder.iter().chain(r.waiting.iter()).any(in_tree) {
                keep.push(Keep::Resource(r.resource.clone()));
            }
        }
    }
    let level = s.roles.get(id).map(|r| r.level);
    if matches!(level, Some(Level::DomainLead | Level::RootCoordinator))
        || !s.reports(id).is_empty()
    {
        keep.push(Keep::Lead);
    }
    keep
}

/// The recommendation for `id`; `None` when it is not an agent.
pub fn recommend(s: &State, id: &str, now: DateTime<Utc>) -> Option<Rec> {
    let a = s.agents.get(id)?;
    let keep: Vec<String> = keeps(s, id, a, now).iter().map(Keep::to_string).collect();
    let tree = worktree_of(s, a).map(|(_, w)| &w.state);
    let seat = crate::spawn::find_spawn(s, id)
        .map(|sp| sp.request.profile.clone())
        .filter(|p| seat_wanted(s, p));
    if !keep.is_empty() {
        return Some(Rec {
            verdict: Verdict::Keep,
            reasons: keep,
            seat,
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
            seat,
        });
    }
    Some(Rec {
        verdict: Verdict::Retire,
        reasons: done,
        seat,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{SpawnQueued, WorktreeState};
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

    #[test]
    fn a_queued_spawn_behind_the_profile_cap_names_the_seat() {
        let mut s = state(AgentState::Idle, 0, 0, true);
        let req = crate::event::SpawnRequested {
            expect: None,
            name: "a".into(),
            agent: ID.into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: Some(1),
            branch: "b".into(),
            profile: "devin".into(),
            brief: String::new(),
            level: None,
            lead: None,
            worktree: None,
            replaces: None,
            handoff: None,
            in_place: false,
            why: String::new(),
        };
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: "agent:h/s/x".into(),
        };
        let ev = crate::event::Envelope::new(
            actor,
            "p",
            crate::event::Known::SpawnRequested(Box::new(req)),
        )
        .into_event();
        let folded = State::fold(std::slice::from_ref(&ev));
        s.spawns = folded.spawns;
        let q = crate::queued::Queued {
            request: SpawnQueued {
                target: "o/r#1".into(),
                args: vec![],
                host: "h".into(),
                dir: "/d".into(),
                reason: "devin at cap 2; wait for one to free".into(),
            },
            by: "x".into(),
            project: "o/r".into(),
            since: Utc::now(),
            phase: Default::default(),
            tell_sent: false,
        };
        s.queued.insert("q".into(), q);
        let r = recommend(&s, ID, Utc::now()).unwrap();
        assert_eq!(r.seat.as_deref(), Some("devin"));
        assert!(r.text().contains("holds a devin seat"), "{}", r.text());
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
        assert_eq!(crate::idle::ended_keeps(&s, ID, &a, now), [Keep::BgJob]);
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
}
