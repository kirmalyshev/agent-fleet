//! The presses of the goals page (#2191): `POST /board/goals`. Whether an event is taken is the
//! fold's to say: a press folds its events on a copy of the state first, and writes them only if
//! each changes its goal. So no rule of `state/goals.rs` is written a second time here.
//!
//! The goal's lead hears each press in the same transaction, the coordinator where no lead can.
//! That tell's `ref` names the press, so a retry after a restart is known.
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
    HOLD, Hub, PRESS_REF, Reject, Scope, Shared, board_operator, board_reject, check_press,
    checked, operator_only,
};
use crate::event::{
    Envelope, GoalAccepted, GoalChangeAccepted, GoalChangeRefused, GoalChanged, GoalClosed,
    GoalOutcome, GoalReturned, Known, MsgSent,
};
use crate::state::{Goal, GoalPhase};

/// How many presses are remembered, so a retried one is taken once.
const PRESSES_KEPT: usize = 512;

/// How far back a refused press is looked for: a retry comes minutes after, not weeks.
const EVENTS_SEARCHED: u32 = 20_000;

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

/// `what`, with the person's own words where they gave some.
fn with(what: &str, words: Option<&str>) -> String {
    match words.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => format!("{what}: {w}"),
        None => what.into(),
    }
}

fn closed(outcome: GoalOutcome) -> &'static str {
    match outcome {
        GoalOutcome::Reached => "closed it as reached",
        GoalOutcome::Dropped => "dropped it",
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
        let answer = match self.press_once(&p, now) {
            Ok(answer) => answer,
            // Refused, but written before a restart: its tell is in the log. The log's end is
            // only searched then, so a press that is taken pays nothing for it.
            Err(refused) => {
                let reference = format!("{PRESS_REF}{}", p.press);
                return match self.store.mentions_newest(&reference, EVENTS_SEARCHED) {
                    Ok(true) => Ok(json!({ "now": now, "duplicate": true })),
                    _ => Err(refused),
                };
            }
        };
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
            match self.goal_presses.held.get(goal) {
                Some(h) if h.held == *held => {
                    self.goal_presses.held.remove(goal);
                    self.holds_changed();
                }
                // Taken back already, or lost with a restart: nothing will be written.
                None if (self.state.goals.get(goal))
                    .is_some_and(|g| *g.phase() == GoalPhase::Proposed) => {}
                _ => {
                    return Err(conflict(
                        "there is nothing to take back: it was written already",
                    ));
                }
            }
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
        let (events, said, no) = match &p.action {
            Action::Accept { version: on, .. } => {
                if *on != version {
                    return Err(stale(g));
                }
                let d = GoalAccepted { goal: id, version };
                let events = vec![at(Known::GoalAccepted(d), None)];
                (
                    events,
                    "accepted it".into(),
                    "there is nothing of this goal to accept",
                )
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
                let current = g.words.known.as_deref().unwrap_or("");
                let same =
                    *text == g.words.text && known.as_deref().is_none_or(|k| k.trim() == current);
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
                let mut said = Vec::new();
                if !same {
                    said.push(format!("changed its words to: {text}"));
                    match known.as_deref().map(str::trim) {
                        Some("") => said.push("took away how we will know it".into()),
                        Some(k) if k != current => said.push(format!("how we will know it: {k}")),
                        _ => {}
                    }
                }
                if *accept {
                    said.push("accepted it".into());
                }
                (events, said.join("; "), "these words cannot be changed so")
            }
            Action::ChangeYes { proposal, .. } => {
                let d = GoalChangeAccepted { goal: id };
                let events = vec![at(Known::GoalChangeAccepted(d), Some(proposal))];
                (
                    events,
                    "accepted the change".into(),
                    "that change no longer waits",
                )
            }
            Action::ChangeNo {
                proposal, words, ..
            } => {
                let d = GoalChangeRefused {
                    goal: id,
                    words: words.clone(),
                };
                let events = vec![at(Known::GoalChangeRefused(d), Some(proposal))];
                let said = with("kept the words and refused the change", words.as_deref());
                (events, said, "that change no longer waits")
            }
            Action::NotYet {
                proposal, words, ..
            } => {
                let d = GoalReturned {
                    goal: id,
                    words: Some(words.clone()),
                };
                let events = vec![at(Known::GoalReturned(d), Some(proposal))];
                let said = with("it is not reached yet", Some(words));
                (events, said, "the goal no longer asks to be closed")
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
                (
                    events,
                    closed(*outcome).into(),
                    "the goal cannot be closed so",
                )
            }
            Action::TakeBack { .. } => unreachable!("answered above"),
        };
        let (tell, coordinator) = self.goal_tell(goal, &p.press, &said, now)?;
        self.write_goal(goal, events, tell, no)?;
        let mut answer = json!({ "now": now });
        if coordinator {
            answer["said"] = json!("coordinator");
        }
        Ok(answer)
    }

    /// Writes `events` if the fold takes every one of them, all or none; else `no`.
    fn write_goal(
        &mut self,
        goal: &str,
        events: Vec<Envelope<Known>>,
        tell: Envelope<Known>,
        no: &str,
    ) -> Result<(), Refused> {
        let mut events = events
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
        // Only now: with nothing to write, no tell goes alone.
        events.push(checked(tell)?);
        self.append_all(events)?;
        Ok(())
    }

    /// The tell of a press, and whether it goes to the coordinator: the goal's lead, or who
    /// proposed it, unless that one is gone or there is none.
    fn goal_tell(
        &self,
        goal: &str,
        press: &str,
        said: &str,
        now: DateTime<Utc>,
    ) -> Result<(Envelope<Known>, bool), Refused> {
        let Some(g) = self.state.goals.get(goal) else {
            return Err(Reject::BadRequest(format!("no goal {goal}")).into());
        };
        let who = if *g.phase() == GoalPhase::Proposed {
            Some(g.words.by.as_str()).filter(|by| by.starts_with("agent:"))
        } else {
            g.answers().lead()
        };
        let who = who.filter(|a| self.state.agent_gone(a, now).is_none());
        let coordinator = who.is_none() || self.state.coordinator() == who;
        let body = Known::MsgSent(MsgSent {
            to: who.unwrap_or(crate::event::COORDINATOR).into(),
            kind: "FYI".into(),
            reference: format!("{PRESS_REF}{press}"),
            text: format!("the operator, on {goal} \"{}\": {said}", g.words.text),
            closes: Vec::new(),
            group: None,
        });
        Ok((event(&g.project, now, body, None), coordinator))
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
                let written = self
                    .goal_tell(&goal, &held.press, "\"Not a goal\": dropped it", now)
                    .and_then(|(tell, _)| self.write_goal(&goal, vec![e], tell, "not taken"));
                if let Err(e) = written {
                    // A failed write is tried again at the next poll. A refusal would be the
                    // same every time: dropped, so that it does not hold the goal for ever.
                    let again = matches!(e.why, Reject::Internal(_));
                    eprintln!(
                        "agent-fleet hub: \"Not a goal\" of {goal} (press {}) was not written{}: {:?}",
                        held.press,
                        if again { "" } else { " and is dropped" },
                        e.why
                    );
                    if again {
                        all = false;
                        continue;
                    }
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
