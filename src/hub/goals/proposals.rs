//! `GET /board/goals/proposals`: the work agents propose in one project, and what became of it
//! (#2823).

use axum::Extension;
use axum::extract::{Query, State as AxState};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Serialize;

use super::ProjectQuery;
use crate::hub::{Scope, Shared, operator_only, reject};
use crate::state::{GoalPhase, State, WorkProposalState};

#[derive(Serialize)]
pub(super) struct Proposals {
    project: String,
    /// Those that wait first, then the decided ones; in both the newest first.
    proposals: Vec<Proposed>,
    /// Whether the page offers "Start it as a goal" and "No": [`crate::writers::WRITERS_ON`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    writes: bool,
}

#[derive(Serialize)]
struct Proposed {
    name: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    gain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<String>,
    by: String,
    at: DateTime<Utc>,
    /// `made`, `accepted`, `declined` or `ended`.
    state: &'static str,
    /// Why it was declined, or what came of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    says: Option<String>,
    /// The goal it was started as.
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
}

/// The proposals that wait, for the Inbox: the newest three, and how many more each project has.
#[derive(Serialize)]
pub(super) struct Suggested {
    newest: Vec<Suggestion>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    more: Vec<More>,
}

#[derive(Serialize)]
struct Suggestion {
    name: String,
    project: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    gain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<String>,
    by: String,
    at: DateTime<Utc>,
}

#[derive(Serialize)]
struct More {
    project: String,
    n: usize,
}

/// In the Inbox; the rest stand on their project's page.
const NEWEST: usize = 3;

pub(super) fn suggested(state: &State) -> Suggested {
    let mut made: Vec<_> = (state.proposals.iter())
        .filter(|(_, p)| p.state == WorkProposalState::Made)
        .collect();
    made.sort_by_key(|(_, p)| std::cmp::Reverse(p.at));
    let mut more = std::collections::BTreeMap::<&str, usize>::new();
    for (_, p) in made.iter().skip(NEWEST) {
        *more.entry(&p.project).or_default() += 1;
    }
    Suggested {
        newest: (made.iter().take(NEWEST))
            .map(|(name, p)| Suggestion {
                name: (*name).clone(),
                project: p.project.clone(),
                text: p.text.clone(),
                gain: p.gain.clone(),
                cost: p.cost.clone(),
                by: p.by.clone(),
                at: p.at,
            })
            .collect(),
        more: (more.into_iter())
            .map(|(project, n)| More {
                project: project.into(),
                n,
            })
            .collect(),
    }
}

fn of(state: &State, project: &str) -> Proposals {
    let mut proposals: Vec<Proposed> = (state.proposals.iter())
        .filter(|(_, p)| p.project == project)
        .map(|(name, p)| {
            let (word, says) = match &p.state {
                WorkProposalState::Made => ("made", None),
                WorkProposalState::Accepted { .. } => ("accepted", None),
                WorkProposalState::Declined { why, .. } => ("declined", why.clone()),
                WorkProposalState::Ended { outcome, .. } => ("ended", Some(outcome.clone())),
            };
            let goal = match &p.state {
                WorkProposalState::Accepted { goal, .. }
                | WorkProposalState::Ended { goal, .. } => goal.clone(),
                _ => None,
            };
            let is_dropped = (goal.as_ref())
                .and_then(|g| state.goals.get(g))
                .is_some_and(|g| matches!(g.phase(), GoalPhase::Dropped { .. }));
            let says = says.or_else(|| is_dropped.then(|| "The goal is dropped".into()));
            Proposed {
                name: name.clone(),
                text: p.text.clone(),
                gain: p.gain.clone(),
                cost: p.cost.clone(),
                by: p.by.clone(),
                at: p.at,
                state: word,
                says,
                goal,
            }
        })
        .collect();
    proposals.sort_by(|a, b| (a.state != "made", b.at).cmp(&(b.state != "made", a.at)));
    Proposals {
        project: project.into(),
        proposals,
        writes: crate::writers::WRITERS_ON,
    }
}

pub(crate) async fn get_proposals(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<ProjectQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let out = of(&hub.lock().unwrap().state, &q.project);
    axum::Json(out).into_response()
}
