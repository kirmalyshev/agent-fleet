//! The presses of the goals page (#2191): `POST /board/goals`. Whether an event is taken is the
//! fold's to say: a press folds its events on a copy of the state first, and writes them only if
//! each changes its goal. So no rule of `state/goals.rs` is written a second time here.
//!
//! "Not a goal" on a proposed goal is held in memory for as long as an answer is, with an Undo.
//! A restart in that time drops the press, and the goal is still proposed.

use std::collections::{BTreeMap, VecDeque};

use axum::Extension;
use axum::Json;
use axum::extract::State as AxState;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{
    HOLD, Hub, Reject, Scope, Shared, board_operator, board_reject, check_press, checked,
    operator_only,
};
use crate::event::{
    Envelope, GoalAccepted, GoalChangeAccepted, GoalChangeRefused, GoalChanged, GoalClosed,
    GoalOutcome, GoalReturned, Known,
};
use crate::state::{Goal, GoalPhase};

/// How many presses are remembered, so a retried one is taken once.
const PRESSES_KEPT: usize = 512;

#[derive(Debug, Deserialize)]
pub(in crate::hub) struct GoalPress {
    press: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
enum Action {
    Accept {
        goal: String,
        version: u32,
    },
    Reword {
        goal: String,
        on: u32,
        text: String,
        known: Option<String>,
        why: Option<String>,
        /// On a proposed goal: the new words and the yes in one press.
        #[serde(default)]
        accept: bool,
    },
    ChangeYes {
        goal: String,
        proposal: String,
    },
    ChangeNo {
        goal: String,
        proposal: String,
        words: Option<String>,
    },
    Close {
        goal: String,
        outcome: GoalOutcome,
        proposal: Option<String>,
        /// "Not a goal": wait for an Undo first.
        #[serde(default)]
        hold: bool,
    },
    NotYet {
        goal: String,
        proposal: String,
        words: String,
    },
    TakeBack {
        goal: String,
        held: String,
    },
}

impl Action {
    fn goal(&self) -> &str {
        match self {
            Self::Accept { goal, .. }
            | Self::Reword { goal, .. }
            | Self::ChangeYes { goal, .. }
            | Self::ChangeNo { goal, .. }
            | Self::Close { goal, .. }
            | Self::NotYet { goal, .. }
            | Self::TakeBack { goal, .. } => goal,
        }
    }
}

/// A "Not a goal" that waits for its Undo.
#[derive(Debug, Clone)]
pub(in crate::hub) struct HeldClose {
    pub held: String,
    press: String,
    pub until: DateTime<Utc>,
    /// The version it was pressed on.
    version: u32,
}

/// What the hub remembers of the presses; none of it is in the log.
#[derive(Default)]
pub(in crate::hub) struct Presses {
    /// The presses taken, with what each was answered.
    taken: VecDeque<(String, Value)>,
    /// By goal.
    pub held: BTreeMap<String, HeldClose>,
}

/// A refusal, with the newest words where the press stood on older ones.
#[derive(Debug)]
pub(in crate::hub) struct Refused {
    why: Reject,
    newest: Option<Value>,
}

impl From<Reject> for Refused {
    fn from(why: Reject) -> Self {
        Refused { why, newest: None }
    }
}

fn conflict(why: &str) -> Refused {
    Reject::Conflict(why.into()).into()
}

fn stale(g: &Goal) -> Refused {
    let w = &g.words;
    let mut newest = json!({ "version": w.version, "text": w.text });
    if let Some(known) = &w.known {
        newest["known"] = json!(known);
    }
    Refused {
        why: Reject::Conflict("the words of this goal changed since the page showed them".into()),
        newest: Some(newest),
    }
}

/// An event of the person about a goal of `project`; `re` is the proposal it answers.
fn event(project: &str, now: DateTime<Utc>, body: Known, re: Option<&str>) -> Envelope<Known> {
    let mut e = Envelope::new(board_operator(), project, body);
    e.ts = now;
    e.re = re.map(str::to_string);
    e
}

impl Hub {
    /// One press. The same `press` again answers as before, with `duplicate`, and writes
    /// nothing.
    pub(in crate::hub) fn goal_press(
        &mut self,
        p: GoalPress,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        check_press(&p.press)?;
        self.close_held_goals(now);
        if let Some((_, answer)) = self
            .goal_presses
            .taken
            .iter()
            .find(|(id, _)| *id == p.press)
        {
            let mut answer = answer.clone();
            answer["duplicate"] = json!(true);
            answer["now"] = json!(now);
            return Ok(answer);
        }
        let answer = self.press_once(&p, now)?;
        let taken = &mut self.goal_presses.taken;
        taken.push_back((p.press, answer.clone()));
        if taken.len() > PRESSES_KEPT {
            taken.pop_front();
        }
        Ok(answer)
    }

    fn press_once(&mut self, p: &GoalPress, now: DateTime<Utc>) -> Result<Value, Refused> {
        let goal = p.action.goal();
        if let Action::TakeBack { held, .. } = &p.action {
            let holds = self.goal_presses.held.get(goal);
            if holds.is_none_or(|h| h.held != *held) {
                return Err(conflict(
                    "there is nothing to take back: it was written already",
                ));
            }
            self.goal_presses.held.remove(goal);
            self.holds_changed();
            return Ok(json!({ "now": now }));
        }
        if self.goal_presses.held.contains_key(goal) {
            return Err(conflict(
                "this goal is being dropped as \"Not a goal\": take that back first",
            ));
        }
        let Some(g) = self.state.goals.get(goal) else {
            return Err(Reject::BadRequest(format!("no goal {goal}")).into());
        };
        let (project, version) = (g.project.clone(), g.words.version);
        let at = |body, re| event(&project, now, body, re);
        let id = goal.to_string();
        let (events, no) = match &p.action {
            Action::Accept { version: on, .. } => {
                if *on != version {
                    return Err(stale(g));
                }
                let d = GoalAccepted { goal: id, version };
                let events = vec![at(Known::GoalAccepted(d), None)];
                (events, "there is nothing of this goal to accept")
            }
            Action::Reword {
                on,
                text,
                known,
                why,
                accept,
                ..
            } => {
                if *on != version {
                    return Err(stale(g));
                }
                let same = *text == g.words.text
                    && known
                        .as_ref()
                        .is_none_or(|k| Some(k) == g.words.known.as_ref() || k.trim().is_empty())
                    && !(g.words.known.is_some() && known.as_deref() == Some(""));
                let mut events = Vec::new();
                if !same {
                    let d = GoalChanged {
                        goal: id.clone(),
                        on: version,
                        text: Some(text.clone()),
                        known: known.clone(),
                        again: None,
                        why: why.clone(),
                    };
                    events.push(at(Known::GoalChanged(d), None));
                }
                if *accept {
                    let version = version + u32::from(!same);
                    let d = GoalAccepted { goal: id, version };
                    events.push(at(Known::GoalAccepted(d), None));
                }
                (events, "these words cannot be changed so")
            }
            Action::ChangeYes { proposal, .. } => {
                let d = GoalChangeAccepted { goal: id };
                let events = vec![at(Known::GoalChangeAccepted(d), Some(proposal))];
                (events, "that change no longer waits")
            }
            Action::ChangeNo {
                proposal, words, ..
            } => {
                let d = GoalChangeRefused {
                    goal: id,
                    words: words.clone(),
                };
                let events = vec![at(Known::GoalChangeRefused(d), Some(proposal))];
                (events, "that change no longer waits")
            }
            Action::NotYet {
                proposal, words, ..
            } => {
                let d = GoalReturned {
                    goal: id,
                    words: Some(words.clone()),
                };
                let events = vec![at(Known::GoalReturned(d), Some(proposal))];
                (events, "the goal no longer asks to be closed")
            }
            Action::Close {
                outcome,
                proposal,
                hold,
                ..
            } => {
                let d = GoalClosed {
                    goal: id,
                    outcome: *outcome,
                    why: None,
                };
                let events = vec![at(Known::GoalClosed(d), proposal.as_deref())];
                if *hold {
                    let proposed = *g.phase() == GoalPhase::Proposed;
                    if !proposed || *outcome != GoalOutcome::Dropped || proposal.is_some() {
                        return Err(conflict("only a proposed goal is held as \"Not a goal\""));
                    }
                    return Ok(self.hold_close(goal, &p.press, version, now));
                }
                (events, "the goal cannot be closed so")
            }
            Action::TakeBack { .. } => unreachable!("answered above"),
        };
        self.write_goal(goal, events, no)?;
        Ok(json!({ "now": now }))
    }

    /// Writes `events` if the fold takes every one of them, all or none; else `no`.
    fn write_goal(
        &mut self,
        goal: &str,
        events: Vec<Envelope<Known>>,
        no: &str,
    ) -> Result<(), Refused> {
        let events = events
            .into_iter()
            .map(checked)
            .collect::<Result<Vec<_>, _>>()?;
        let mut trial = self.state.clone();
        for e in &events {
            let before = trial.goals.get(goal).cloned();
            trial.apply(e);
            if trial.goals.get(goal) == before.as_ref() {
                return Err(conflict(no));
            }
        }
        if events.is_empty() {
            return Err(conflict(no));
        }
        self.append_all(events)?;
        Ok(())
    }

    fn hold_close(&mut self, goal: &str, press: &str, version: u32, now: DateTime<Utc>) -> Value {
        let held = HeldClose {
            held: ulid::Ulid::new().to_string(),
            press: press.into(),
            until: now + HOLD,
            version,
        };
        let answer = json!({ "now": now, "held": held.held, "until": held.until });
        self.goal_presses.held.insert(goal.into(), held);
        self.holds_changed();
        answer
    }

    /// The board shows the held presses, and no event says when they change.
    fn holds_changed(&mut self) {
        self.board_cache = [None, None];
        self.waiters.changed();
    }

    /// Writes `goal.closed` for every "Not a goal" whose time is up, unless the goal is no
    /// longer proposed at the version it was pressed on. Returns whether all were written.
    pub(in crate::hub) fn close_held_goals(&mut self, now: DateTime<Utc>) -> bool {
        let due: Vec<(String, HeldClose)> = (self.goal_presses.held.iter())
            .filter(|(_, h)| h.until <= now)
            .map(|(goal, h)| (goal.clone(), h.clone()))
            .collect();
        let mut all = true;
        for (goal, held) in due {
            let still =
                self.state.goals.get(&goal).filter(|g| {
                    *g.phase() == GoalPhase::Proposed && g.words.version == held.version
                });
            if let Some(project) = still.map(|g| g.project.clone()) {
                let d = GoalClosed {
                    goal: goal.clone(),
                    outcome: GoalOutcome::Dropped,
                    why: None,
                };
                let e = event(&project, now, Known::GoalClosed(d), None);
                if let Err(e) = self.write_goal(&goal, vec![e], "not taken") {
                    eprintln!(
                        "agent-fleet hub: \"Not a goal\" of {goal} (press {}) was not written: {:?}",
                        held.press, e.why
                    );
                    // Tried again at the next poll.
                    all = false;
                    continue;
                }
            }
            self.goal_presses.held.remove(&goal);
            self.holds_changed();
        }
        all
    }
}

/// `POST /board/goals`.
pub(in crate::hub) async fn post_goal(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(p): Json<GoalPress>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    let now = Utc::now();
    let done = operator_only(&scope)
        .map_err(Refused::from)
        .and_then(|()| hub.goal_press(p, now));
    match done {
        Ok(answer) => Json(answer).into_response(),
        Err(r) => {
            let extra = match r.newest {
                Some(newest) => json!({ "newest": newest }),
                None => json!({}),
            };
            board_reject(r.why, now, extra)
        }
    }
}

#[cfg(test)]
mod tests;
