//! Proposals (#2823): work an agent proposes, whether it is taken, and what came of it.

use super::*;
use crate::event::over_goal_limit;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkProposal {
    pub project: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
    pub by: String,
    pub at: DateTime<Utc>,
    pub state: WorkProposalState,
}

/// `Declined` and `Ended` are not left: what is proposed again is a new proposal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkProposalState {
    Made,
    Accepted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        by: String,
        at: DateTime<Utc>,
    },
    Declined {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        by: String,
        at: DateTime<Utc>,
    },
    Ended {
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        at: DateTime<Utc>,
    },
}

pub enum ProposalMove<'a> {
    Accept {
        goal: Option<&'a str>,
        task: Option<&'a str>,
        by: &'a str,
        at: DateTime<Utc>,
    },
    Decline {
        why: Option<&'a str>,
        by: &'a str,
        at: DateTime<Utc>,
    },
    End {
        outcome: &'a str,
        at: DateTime<Utc>,
    },
}

impl WorkProposalState {
    /// The transition table. `None`: refused.
    pub fn next(&self, e: &ProposalMove) -> Option<WorkProposalState> {
        let own = |s: &Option<&str>| s.map(str::to_string);
        Some(match (self, e) {
            (Self::Made, ProposalMove::Accept { goal, task, by, at }) => Self::Accepted {
                goal: own(goal),
                task: own(task),
                by: (*by).into(),
                at: *at,
            },
            (Self::Made, ProposalMove::Decline { why, by, at }) => Self::Declined {
                why: own(why),
                by: (*by).into(),
                at: *at,
            },
            (Self::Accepted { goal, task, .. }, ProposalMove::End { outcome, at }) => Self::Ended {
                outcome: (*outcome).into(),
                goal: goal.clone(),
                task: task.clone(),
                at: *at,
            },
            _ => return None,
        })
    }
}

impl State {
    pub(super) fn fold_proposals(&mut self, e: &Event, k: &Known) {
        if over_goal_limit(k).is_some() {
            return;
        }
        let by = e.actor.id.as_str();
        let at = e.ts;
        let (name, step) = match k {
            Known::ProposalMade(d) => {
                self.proposals
                    .entry(d.proposal.clone())
                    .or_insert_with(|| WorkProposal {
                        project: d.project.clone(),
                        text: d.text.clone(),
                        gain: d.gain.clone(),
                        cost: d.cost.clone(),
                        by: by.into(),
                        at,
                        state: WorkProposalState::Made,
                    });
                return;
            }
            Known::ProposalAccepted(d) => (
                &d.proposal,
                ProposalMove::Accept {
                    goal: d.goal.as_deref(),
                    task: d.task.as_deref(),
                    by,
                    at,
                },
            ),
            Known::ProposalDeclined(d) => (
                &d.proposal,
                ProposalMove::Decline {
                    why: d.why.as_deref(),
                    by,
                    at,
                },
            ),
            Known::ProposalEnded(d) => (
                &d.proposal,
                ProposalMove::End {
                    outcome: &d.outcome,
                    at,
                },
            ),
            _ => return,
        };
        if let Some(p) = self.proposals.get_mut(name)
            && let Some(next) = p.state.next(&step)
        {
            p.state = next;
        }
    }
}
