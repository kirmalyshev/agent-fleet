//! What ends the work of an agent for the cleanup (`idle.task_ended`) and for its lead's `retire`
//! with no card: a task that ended, or with none, its own merged pull request or a task that is
//! another's now (#2797). The state alone is read here; `retire::merged_pr_keeps` asks GitHub.

use crate::event::Level;
use crate::pr_lifecycle::PrLifecycle;
use crate::state::State;

/// Why the work of an agent has ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ended {
    /// It holds or finished a task, or another agent replaced it. An open task keeps it by
    /// itself (`Keep::OpenTasks`).
    Task,
    /// Every task it gave back is another's now, or its lead took it.
    HandedOn,
    /// It has no task, and the fold shows its own pull request merged at its tree's head.
    Merged(Merged),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Merged {
    pub repo: String,
    pub pr: u64,
    pub sha: String,
    pub branch: String,
    pub tree: String,
}

const NONE: &str = "it has no task that ended";
/// How `ended` ends its reason when a lead gave more work by a tell.
pub(crate) const MORE: &str = "after the last word of its lead";

/// What ended the work of `id`; `Err`: nothing did, and why. `by_lead`: a lead above asks. The
/// cleanup by itself asks more: a lead may give the next work by a tell, and of a task given back
/// that nobody holds only a lead knows that this agent's part of it is done (#3010).
pub(crate) fn ended(s: &State, id: &str, by_lead: bool) -> Result<Ended, String> {
    if s.superseded(id).is_some() || s.tasks.values().any(|t| t.owner_or_finisher() == Some(id)) {
        return Ok(Ended::Task);
    }
    let (ended, at) = if let Some(back) = s.given_back.get(id) {
        for task in back.keys() {
            let holder = s.tasks.get(task).and_then(|t| t.owner_or_finisher());
            if holder.is_none() && !by_lead {
                return Err(format!("{NONE}: {task}, which it held, is nobody's now"));
            }
        }
        (Ended::HandedOn, back.values().map(|b| b.at).max())
    } else {
        let (merged, at) = merged(s, id).ok_or(NONE)?;
        (Ended::Merged(merged), Some(at))
    };
    if !by_lead && s.lead_work.get(id).is_some_and(|t| Some(*t) > at) {
        return Err(format!("{NONE} {MORE}"));
    }
    Ok(ended)
}

/// The open tasks `id` gave back that nobody holds now: a lead that ends it is told them.
pub(crate) fn nobodys<'a>(s: &'a State, id: &str) -> Vec<&'a str> {
    let back = s.given_back.get(id).into_iter().flat_map(|b| b.keys());
    back.filter(|task| {
        s.tasks
            .get(*task)
            .is_some_and(|t| t.owner_or_finisher().is_none() && !t.state().is_terminal())
    })
    .map(String::as_str)
    .collect()
}

/// The pull request of `id` that merged, and when: named by its READY, or of its spawn's branch,
/// in its spawn's repository, ended in its life at the very head its tree has. Not for an agent
/// that reviews, leads, was adopted or has no tree of its own.
fn merged(s: &State, id: &str) -> Option<(Merged, chrono::DateTime<chrono::Utc>)> {
    let sp = crate::state::find_spawn(s, id)?;
    let leads = s
        .roles
        .get(id)
        .is_some_and(|r| r.level != Level::Implementer);
    if sp.adopted
        || sp.request.in_place
        || leads
        || s.reviewer_record(sp)
        || crate::state::borrowed(s, sp)
    {
        return None;
    }
    let tree = &crate::state::worktree_of(s, s.agents.get(id)?)?.1.state;
    let own = sp.result().and_then(|r| r.branch.as_ref());
    let own = own.unwrap_or(&sp.request.branch);
    let repo = &sp.request.repo;
    let told = s.delivered.get(id).and_then(|d| {
        let (slug, pr) = crate::state::pr_of(d.what.strip_prefix("READY ")?, "")?;
        slug.eq_ignore_ascii_case(repo).then_some(pr)
    });
    s.prs.iter().find_map(|(key, pr)| {
        let PrLifecycle::Ended(end) = pr else {
            return None;
        };
        let (slug, n) = key.rsplit_once('#')?;
        let n: u64 = n.parse().ok()?;
        let named = match told {
            Some(pr) => pr == n,
            None => tree.branch.as_deref() == Some(own),
        };
        (named
            && slug.eq_ignore_ascii_case(repo)
            && !end.closed
            && end.at > sp.since
            && tree.head == end.sha)
            .then(|| {
                let merged = Merged {
                    repo: repo.clone(),
                    pr: n,
                    sha: end.sha.clone(),
                    branch: tree.branch.clone().unwrap_or_else(|| own.clone()),
                    tree: tree.path.clone(),
                };
                (merged, end.at)
            })
    })
}
