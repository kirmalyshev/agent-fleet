//! `GET /board/goals/proposals`: the work agents propose in one project, and what became of it
//! (#2823).

use axum::Extension;
use axum::extract::{Query, State as AxState};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Serialize;

use super::ProjectQuery;
use crate::hub::{Scope, Shared, operator_only, reject};
use crate::state::{State, WorkProposalState};

#[derive(Serialize)]
pub(super) struct Proposals {
    project: String,
    /// Those that wait first, then the decided ones; in both the newest first.
    proposals: Vec<Proposed>,
    /// Whether the page offers "Accept" and "Decline": [`crate::writers::WRITERS_ON`].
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
            Proposed {
                name: name.clone(),
                text: p.text.clone(),
                gain: p.gain.clone(),
                cost: p.cost.clone(),
                by: p.by.clone(),
                at: p.at,
                state: word,
                says,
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
