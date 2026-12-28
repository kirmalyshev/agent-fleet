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

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> DateTime<Utc> {
        "2026-01-05T10:00:00Z".parse().unwrap()
    }

    #[test]
    fn the_table_lists_every_legal_move_and_no_other() {
        let at = at();
        let states = [
            WorkProposalState::Made,
            WorkProposalState::Accepted {
                goal: None,
                task: None,
                by: "a".into(),
                at,
            },
            WorkProposalState::Declined {
                why: None,
                by: "a".into(),
                at,
            },
            WorkProposalState::Ended {
                outcome: "done".into(),
                goal: None,
                task: None,
                at,
            },
        ];
        let moves = [
            ProposalMove::Accept {
                goal: None,
                task: None,
                by: "a",
                at,
            },
            ProposalMove::Decline {
                why: None,
                by: "a",
                at,
            },
            ProposalMove::End {
                outcome: "done",
                at,
            },
        ];
        // (from, move) -> to
        let legal = [(0, 0, 1), (0, 1, 2), (1, 2, 3)];
        for (from, state) in states.iter().enumerate() {
            for (m, step) in moves.iter().enumerate() {
                let want = (legal.iter())
                    .find(|(f, v, _)| (*f, *v) == (from, m))
                    .map(|(_, _, to)| states[*to].clone());
                assert_eq!(state.next(step), want, "{from} {m}");
            }
        }
    }

    /// #2823: the four events fold into one proposal, which the snapshot keeps.
    #[test]
    fn a_proposal_is_made_accepted_and_ended() {
        use crate::event::*;
        let mut s = State::default();
        let say = |s: &mut State, body: Known| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            };
            s.apply(&Envelope::new(actor, "p", body).into_event());
        };
        say(
            &mut s,
            Known::ProposalMade(ProposalMade {
                proposal: "one".into(),
                project: "p".into(),
                text: "cache the build".into(),
                gain: Some("ten minutes".into()),
                cost: None,
            }),
        );
        say(
            &mut s,
            Known::ProposalAccepted(ProposalAccepted {
                proposal: "one".into(),
                goal: None,
                task: Some("task:p/1".into()),
            }),
        );
        say(
            &mut s,
            Known::ProposalDeclined(ProposalDeclined {
                proposal: "one".into(),
                why: None,
            }),
        );
        say(
            &mut s,
            Known::ProposalEnded(ProposalEnded {
                proposal: "one".into(),
                outcome: "eight minutes".into(),
            }),
        );
        assert!(matches!(
            &s.proposals["one"].state,
            WorkProposalState::Ended { task: Some(t), .. } if t == "task:p/1"
        ));
        let v = serde_json::to_value(&s).unwrap();
        let back: State = serde_json::from_value(v).unwrap();
        assert_eq!(back.proposals, s.proposals);
    }
}
