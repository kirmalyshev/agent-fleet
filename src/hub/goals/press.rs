//! The presses of the goals page (#2191): `POST /board/goals`. Whether an event is taken is the
//! fold's to say: a press folds its events on a copy of the state first, and writes them only if
//! each changes its goal. So no rule of `state/goals.rs` is written a second time here.
//!
//! The goal's lead hears each press in the same transaction, the coordinator where no lead can.
//! That tell's `ref` names the press, so a retry after a restart is known.
//!
//! "Not a goal" on a proposed goal is held in memory for as long as an answer is, with an Undo.
//! A restart in that time drops the press, and the goal is still proposed.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    AnswerMarked, Body, DecisionRestored, DecisionStruck, Envelope, GoalAccepted,
    GoalChangeAccepted, GoalChangeRefused, GoalChanged, GoalClosed, GoalCreated, GoalGiven,
    GoalMoved, GoalNoQuestions, GoalOrdered, GoalOutcome, GoalPaused, GoalReopened, GoalResumed,
    GoalReturned, GoalRoundAnswered, GoalUnderstood, GoalWorkflow, Known, LinkRole, MsgSent,
    RoundAnswer, TaskGoalSet, TaskOrdered, WorkflowMode, over_goal_limit,
};
use crate::priority::{goals_in_queue, project_at};
use crate::state::decisions::{Book, Entry, Kind, Standing, because};
use crate::state::{
    AskState, Goal, GoalPhase, MAX_LINKS, State, TaskRow, WorkProposal, WorkProposalState,
    web_address,
};

/// How many presses are remembered, so a retried one is taken once.
const PRESSES_KEPT: usize = 512;

/// How far back a refused press is looked for: a retry comes minutes after, not weeks.
const EVENTS_SEARCHED: u32 = 20_000;

/// `MAX_CHARS.name` of `web/src/goals.ts`.
const MAX_PROJECT: usize = 100;
/// `MAX_CHARS.words` of `web/src/goals.ts`.
const MAX_WORDS: usize = 500;

/// The project a press names.
fn project_named(name: &str) -> Result<&str, Refused> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_PROJECT {
        return Err(conflict("name a project"));
    }
    Ok(name)
}

/// The goal an event of a press is about.
fn goal_named(k: &Known) -> Option<&str> {
    Some(match k {
        Known::GoalAccepted(d) => &d.goal,
        Known::GoalChanged(d) => &d.goal,
        Known::GoalChangeAccepted(d) => &d.goal,
        Known::GoalChangeRefused(d) => &d.goal,
        Known::GoalClosed(d) => &d.goal,
        Known::GoalCreated(d) => &d.goal,
        Known::GoalGiven(d) => &d.goal,
        Known::GoalMoved(d) => &d.goal,
        Known::GoalReopened(d) => &d.goal,
        Known::GoalReturned(d) => &d.goal,
        Known::GoalRoundAnswered(d) => &d.goal,
        Known::GoalUnderstood(d) => &d.goal,
        Known::GoalWorkflow(d) => &d.goal,
        Known::GoalPaused(d) => &d.goal,
        Known::GoalResumed(d) => &d.goal,
        _ => return None,
    })
}

/// What "Change" on a goal's page does to its stages.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StageAct {
    Interview,
    Skip,
    Pause,
    Resume,
}

#[derive(Debug, Deserialize)]
pub(in crate::hub) struct GoalPress {
    press: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
enum Action {
    /// Answers to the open round of a goal's lead (#3035); `rest`: "All as recommended".
    Round {
        goal: String,
        round: String,
        #[serde(default)]
        answers: Vec<RoundAnswer>,
        #[serde(default)]
        rest: bool,
        via: String,
    },
    /// "Yes, that is it" on the summary.
    Understood {
        goal: String,
        summary: String,
    },
    /// "Not yet" on the summary, with what is not right.
    NotUnderstood {
        goal: String,
        summary: String,
        words: String,
        via: String,
    },
    /// "Ask me first", "Start without questions", "Pause" and "Resume" on a goal's page.
    Stages {
        goal: String,
        act: StageAct,
        #[serde(default)]
        why: String,
        #[serde(default)]
        ends: String,
        until: Option<DateTime<Utc>>,
    },
    /// "Start without questions" at a Start new text.
    NoQuestions {
        start: String,
    },
    /// "Add a link" on a goal's page.
    Link {
        goal: String,
        url: String,
        title: Option<String>,
        /// "Source", not "Related".
        #[serde(default)]
        source: bool,
    },
    /// "Start it as a goal" and "No" on a proposal of work.
    Proposal {
        proposal: String,
        accept: bool,
        /// The goal's words as the person left them; absent: the proposal's.
        text: Option<String>,
        known: Option<String>,
    },
    /// "Undo" of a start, while nobody has taken the goal up.
    Unstart {
        proposal: String,
    },
    /// "Who leads": no `lead` is "Nobody".
    Lead {
        project: String,
        lead: Option<String>,
    },
    /// An arrow of "In order": the goal, or the task, goes `up` or down past `past`, which the
    /// page showed beside it. The hub says where that is; the page names no order and no writer.
    Place {
        goal: Option<String>,
        task: Option<String>,
        #[serde(default)]
        up: bool,
        past: String,
    },
    /// "Order of projects", as the window left it.
    Order {
        projects: Vec<String>,
    },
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
    Again {
        goal: String,
        on: u32,
        version: u32,
    },
    Give {
        goal: String,
        /// Absent: the coordinator chooses.
        lead: Option<String>,
    },
    Move {
        goal: String,
        project: String,
    },
    Reopen {
        goal: String,
    },
    /// "Put under a goal"; no `goal` takes it off.
    Task {
        task: String,
        goal: Option<String>,
    },
    /// "Move" under a sent text.
    Given {
        given: String,
        to: To,
    },
    /// "Strike out" on a note.
    Strike {
        note: String,
    },
    /// "Undo" of a strike.
    Undo {
        strike: String,
    },
    /// "It is a decision", on what was marked a question or a comment.
    IsDecision {
        answer: String,
    },
    /// "This was mine to decide", on a question a lead answered.
    Claim {
        ask: String,
        /// What it should be; none: "Leave it, but ask me next time".
        words: Option<String>,
    },
    /// The person saw these notes: they are not new any more. No event: a note in the hub's
    /// store, for every screen.
    Seen {
        notes: Vec<String>,
    },
    /// What is right in place of a struck note, in the person's words: a tell to those who go by
    /// it, and nothing else.
    Tell {
        note: String,
        words: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum To {
    Goal {
        goal: String,
    },
    /// A goal of its own in the project it names, with the words of the sent text.
    New {
        new: String,
    },
    Word(None_),
}

#[derive(Debug, Deserialize)]
enum None_ {
    #[serde(rename = "none")]
    None,
}

/// What the coordinator is told where the operator names no lead; the goals' list looks for it.
pub(super) const ASK_FOR_A_LEAD: &str = "give it to a lead";

impl Action {
    /// The goal the press names, where it is about one.
    fn goal(&self) -> Option<&str> {
        match self {
            Self::Accept { goal, .. }
            | Self::Reword { goal, .. }
            | Self::ChangeYes { goal, .. }
            | Self::ChangeNo { goal, .. }
            | Self::Close { goal, .. }
            | Self::NotYet { goal, .. }
            | Self::TakeBack { goal, .. }
            | Self::Again { goal, .. }
            | Self::Give { goal, .. }
            | Self::Move { goal, .. }
            | Self::Reopen { goal }
            | Self::Round { goal, .. }
            | Self::Understood { goal, .. }
            | Self::NotUnderstood { goal, .. }
            | Self::Stages { goal, .. } => Some(goal),
            Self::Link { .. }
            | Self::NoQuestions { .. }
            | Self::Proposal { .. }
            | Self::Unstart { .. }
            | Self::Lead { .. }
            | Self::Place { .. }
            | Self::Order { .. }
            | Self::Task { .. }
            | Self::Given { .. }
            | Self::Strike { .. }
            | Self::Undo { .. }
            | Self::IsDecision { .. }
            | Self::Claim { .. }
            | Self::Seen { .. }
            | Self::Tell { .. } => None,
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

impl Presses {
    /// Forgets what was answered, so that a press whose writes are gone is taken again. A held
    /// close is no event yet and stays: it was answered to a person.
    pub(in crate::hub) fn forget_taken(&mut self) {
        self.taken.clear();
    }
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

/// Words of any length were proposed; a tell keeps the start of them.
fn start_of(words: &str) -> String {
    let mut start: String = words.chars().take(200).collect();
    if start.len() < words.len() {
        start.push('…');
    }
    start
}

/// What the tell of a press on a decision says to one who reads it; `own`: they wrote it.
fn said(what: &str, words: &str, wrote: bool, own: bool) -> String {
    let who = if own { "you" } else { "was" };
    match (wrote, own) {
        (false, _) => format!("the operator {what}: \"{words}\""),
        (true, true) => format!("the operator {what} what {who} wrote down as theirs: \"{words}\""),
        (true, false) => {
            format!("the operator {what} what {who} written down as theirs: \"{words}\"")
        }
    }
}

/// The answer of a press on a decision: whom the hub told, by name.
fn told(now: DateTime<Utc>, to: Vec<String>) -> Value {
    let mut answer = answer(now, to == [crate::event::COORDINATOR]);
    answer["told"] = json!(to);
    answer
}

/// The tell of the press `press` to `to`.
fn fyi(to: String, press: &str, text: String) -> Known {
    Known::MsgSent(MsgSent {
        to,
        kind: "FYI".into(),
        reference: format!("{PRESS_REF}{press}"),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    })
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

fn answer(now: DateTime<Utc>, coordinator: bool) -> Value {
    let mut answer = json!({ "now": now });
    if coordinator {
        answer["said"] = json!("coordinator");
    }
    answer
}

/// The person hangs `task` on `goal`, or takes it off.
fn hang(project: &str, task: &str, goal: Option<&str>, now: DateTime<Utc>) -> Envelope<Known> {
    let body = Known::TaskGoalSet(TaskGoalSet {
        goal: goal.map(str::to_string),
    });
    let mut e = event(project, now, body, None);
    e.task = Some(task.into());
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

    /// "Start without questions": the goal made from the Start new text `start` begins with none.
    pub(in crate::hub) fn no_questions(
        &mut self,
        start: &str,
        now: DateTime<Utc>,
    ) -> Result<(), Reject> {
        let body = Known::GoalNoQuestions(GoalNoQuestions {
            start: start.to_string(),
        });
        let e = checked(event("default", now, body, None))?;
        if let Some(why) = self.state.refuses_stages(&e) {
            return Err(Reject::Conflict(why));
        }
        self.append_all(vec![e])?;
        Ok(())
    }

    fn press_once(&mut self, p: &GoalPress, now: DateTime<Utc>) -> Result<Value, Refused> {
        match &p.action {
            Action::NoQuestions { start } => {
                self.no_questions(start, now)?;
                return Ok(answer(now, false));
            }
            Action::Link {
                goal,
                url,
                title,
                source,
            } => {
                let on = crate::writers::WRITERS_ON;
                return self.press_link(goal, url, title.as_deref(), *source, now, on);
            }
            Action::Proposal {
                proposal,
                accept,
                text,
                known,
            } => {
                let on = crate::writers::WRITERS_ON;
                return if *accept {
                    let words = (text.as_deref(), known.as_deref());
                    self.press_start(proposal, words, &p.press, now, on)
                } else {
                    self.press_no(proposal, &p.press, now, on)
                };
            }
            Action::Unstart { proposal } => {
                let on = crate::writers::WRITERS_ON;
                return self.press_unstart(proposal, &p.press, now, on);
            }
            Action::Lead { project, lead } => {
                let on = crate::writers::WRITERS_ON;
                return self.press_lead(project, lead.as_deref(), &p.press, now, on);
            }
            Action::Place {
                goal,
                task,
                up,
                past,
            } => return self.press_place(goal.as_deref(), task.as_deref(), *up, past, now),
            Action::Order { projects } => {
                return self.press_order(projects, now, crate::writers::WRITERS_ON);
            }
            Action::Task { task, goal } => {
                return self.press_task(task, goal.as_deref(), &p.press, now);
            }
            Action::Given { given, to } => return self.press_given(given, to, &p.press, now),
            Action::Strike { note } => return self.press_strike(note, &p.press, now),
            Action::Undo { strike } => return self.press_undo(strike, &p.press, now),
            Action::Claim { ask, words } => {
                let on = crate::writers::WRITERS_ON;
                return self.press_claim(ask, words.as_deref(), &p.press, now, on);
            }
            Action::Seen { notes } => return self.press_seen(notes, now),
            Action::Tell { note, words } => {
                return self.press_tell(note, words, &p.press, now);
            }
            Action::IsDecision { answer } => {
                return self.press_is_decision(answer, &p.press, now);
            }
            _ => {}
        }
        let goal = p.action.goal().unwrap_or_default();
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
        self.refuses_held(goal)?;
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
                let d = GoalAccepted {
                    said: None,
                    goal: id,
                    version,
                };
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
                    let d = GoalAccepted {
                        said: None,
                        goal: id,
                        version,
                    };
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
                let d = GoalChangeAccepted {
                    goal: id,
                    said: None,
                };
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
            Action::Again {
                on, version: old, ..
            } => {
                if *on != version {
                    return Err(stale(g));
                }
                let words = self.goal_words(g)?;
                let Some((text, known)) = (*old as usize)
                    .checked_sub(1)
                    .and_then(|i| words.get(i))
                    .filter(|_| *old < version)
                else {
                    return Err(conflict("that version cannot be taken again"));
                };
                let d = GoalChanged {
                    goal: id,
                    on: version,
                    text: Some(text.clone()),
                    known: Some(known.clone().unwrap_or_default()),
                    again: Some(*old),
                    why: None,
                };
                let events = vec![at(Known::GoalChanged(d), None)];
                let said = format!("took version {old} again: {text}");
                (events, said, "these words are the same as now")
            }
            Action::Give { lead: None, .. } => {
                if g.phase().ended() {
                    return Err(conflict("an ended goal is given to nobody"));
                }
                let said = ASK_FOR_A_LEAD;
                let (tell, _) = self.goal_tell(&self.state, goal, &p.press, said, now, true)?;
                self.append(checked(tell)?)?;
                return Ok(json!({ "now": now, "said": "coordinator" }));
            }
            Action::Give {
                lead: Some(lead), ..
            } => {
                if g.answers().lead() == Some(lead.as_str()) {
                    return Err(conflict(&g.has_already(goal, lead)));
                }
                let d = GoalGiven {
                    goal: id,
                    lead: lead.clone(),
                };
                let events = vec![at(Known::GoalGiven(d), None)];
                let said = format!(
                    "gave it to you. Confirm the words you work to (`agent-fleet goal confirm \
                     {goal} {version}`)"
                );
                let said = if *g.phase() == GoalPhase::Proposed {
                    format!("gave it to {lead}")
                } else {
                    said
                };
                (events, said, "the goal cannot be given so")
            }
            Action::Move { project: to, .. } => {
                let to = project_named(to)?;
                if to == project {
                    return Err(conflict("name another project"));
                }
                let d = GoalMoved {
                    goal: id,
                    project: to.into(),
                };
                let events = vec![at(Known::GoalMoved(d), None)];
                let said = format!("moved it to {to}");
                (events, said, "an ended goal does not move")
            }
            Action::Reopen { .. } => {
                let (GoalPhase::Reached { closed, .. } | GoalPhase::Dropped { closed, .. }) =
                    g.phase()
                else {
                    return Err(conflict("the goal is not ended"));
                };
                let d = GoalReopened { goal: id };
                let events = vec![at(Known::GoalReopened(d), Some(closed))];
                (
                    events,
                    "reopened it".into(),
                    "the goal cannot be reopened so",
                )
            }
            Action::Round {
                round,
                answers,
                rest,
                via,
                ..
            } => {
                let d = GoalRoundAnswered {
                    goal: id.clone(),
                    answers: answers.clone(),
                    rest_as_recommended: *rest,
                    not_yet: None,
                    via: via.clone(),
                };
                let events = vec![at(Known::GoalRoundAnswered(d), Some(round))];
                (
                    events,
                    format!(
                        "answered your questions (`agent-fleet goal interview {id}` shows them)"
                    ),
                    "these answers change nothing",
                )
            }
            Action::Understood { summary, .. } => {
                let d = GoalUnderstood { goal: id };
                let events = vec![at(Known::GoalUnderstood(d), Some(summary))];
                (
                    events,
                    "said yes to your summary: the work may start".into(),
                    "there is no summary to say yes to",
                )
            }
            Action::NotUnderstood {
                summary,
                words,
                via,
                ..
            } => {
                let d = GoalRoundAnswered {
                    goal: id,
                    answers: Vec::new(),
                    rest_as_recommended: false,
                    not_yet: Some(words.clone()),
                    via: via.clone(),
                };
                let events = vec![at(Known::GoalRoundAnswered(d), Some(summary))];
                (
                    events,
                    format!("said not yet to your summary: {words}"),
                    "there is no summary to say not yet to",
                )
            }
            Action::Stages {
                act,
                why,
                ends,
                until,
                ..
            } => {
                let workflow = |mode| {
                    Known::GoalWorkflow(GoalWorkflow {
                        goal: id.clone(),
                        mode,
                        words: None,
                    })
                };
                let (body, said) = match act {
                    StageAct::Interview => (
                        workflow(WorkflowMode::Interview),
                        "asks to be asked first: nothing new starts before their yes".to_string(),
                    ),
                    StageAct::Skip => (
                        workflow(WorkflowMode::None),
                        "lets the goal start without questions".into(),
                    ),
                    StageAct::Pause => (
                        Known::GoalPaused(GoalPaused {
                            goal: id.clone(),
                            why: why.clone(),
                            ends: ends.clone(),
                            until: *until,
                        }),
                        format!("paused it: {why}"),
                    ),
                    StageAct::Resume => (
                        Known::GoalResumed(GoalResumed {
                            said: None,
                            goal: id.clone(),
                        }),
                        "resumed it".into(),
                    ),
                };
                (vec![at(body, None)], said, "the goal does not stand so")
            }
            Action::NoQuestions { .. }
            | Action::Link { .. }
            | Action::Proposal { .. }
            | Action::Unstart { .. }
            | Action::Lead { .. }
            | Action::Order { .. }
            | Action::Place { .. }
            | Action::TakeBack { .. }
            | Action::Task { .. }
            | Action::Given { .. }
            | Action::Strike { .. }
            | Action::Undo { .. }
            | Action::IsDecision { .. }
            | Action::Claim { .. }
            | Action::Seen { .. }
            | Action::Tell { .. } => {
                unreachable!("answered above")
            }
        };
        let gives = matches!(p.action, Action::Give { .. });
        let coordinator = self.write_goals(&p.press, goal, &said, events, gives, now, no)?;
        Ok(answer(now, coordinator))
    }

    fn refuses_held(&self, goal: &str) -> Result<(), Refused> {
        if self.goal_presses.held.contains_key(goal) {
            return Err(conflict(
                "this goal is being dropped as \"Not a goal\": take that back first",
            ));
        }
        Ok(())
    }

    /// Writes `events` if the hub and the fold take every one of them, all or none, with one tell
    /// about `told`; else `no`. The tell goes to who answered for the goal before the press, with
    /// `after` to who does once it is written. Returns whether it went to the coordinator.
    #[allow(clippy::too_many_arguments)]
    fn write_goals(
        &mut self,
        press: &str,
        told: &str,
        said: &str,
        events: Vec<Envelope<Known>>,
        after: bool,
        now: DateTime<Utc>,
        no: &str,
    ) -> Result<bool, Refused> {
        let mut trial = self.state.clone();
        let mut written = Vec::new();
        for e in events {
            if let Some(why) = trial.refuses_goal(&e.body) {
                return Err(Reject::Conflict(why).into());
            }
            let e = checked(e)?;
            if let Some(why) = trial.refuses_stages(&e) {
                return Err(Reject::Conflict(why).into());
            }
            let of = |state: &State| {
                let task = e.task.as_ref().and_then(|t| state.tasks.get(t));
                let goal = match &e.body {
                    Body::Known(k) => goal_named(k),
                    Body::Unknown(_) => None,
                };
                (
                    goal.and_then(|g| state.goals.get(g)).cloned(),
                    task.and_then(|t| t.goal.clone()),
                )
            };
            let before = of(&trial);
            trial.apply(&e);
            if of(&trial) == before {
                return Err(conflict(no));
            }
            written.push(e);
        }
        if written.is_empty() {
            return Err(conflict(no));
        }
        // Only now: with nothing to write, no tell goes alone.
        let new = !self.state.goals.contains_key(told);
        let state = if after || new { &trial } else { &self.state };
        let (tell, coordinator) = self.goal_tell(state, told, press, said, now, false)?;
        written.push(checked(tell)?);
        self.append_all(written)?;
        Ok(coordinator)
    }

    /// The tell of a press, and whether it goes to the coordinator: the goal's lead, or who
    /// proposed it, unless that one is gone or there is none.
    fn goal_tell(
        &self,
        state: &State,
        goal: &str,
        press: &str,
        said: &str,
        now: DateTime<Utc>,
        to_coordinator: bool,
    ) -> Result<(Envelope<Known>, bool), Refused> {
        let Some(g) = state.goals.get(goal) else {
            return Err(Reject::BadRequest(format!("no goal {goal}")).into());
        };
        let who = if *g.phase() == GoalPhase::Proposed {
            Some(g.words.by.as_str()).filter(|by| by.starts_with("agent:"))
        } else {
            g.answers().lead()
        };
        let who = who.filter(|a| !to_coordinator && state.agent_gone(a, now).is_none());
        let coordinator = who.is_none() || state.coordinator() == who;
        let body = Known::MsgSent(MsgSent {
            to: who.unwrap_or(crate::event::COORDINATOR).into(),
            kind: "FYI".into(),
            reference: format!("{PRESS_REF}{press}"),
            text: format!("the operator, on {goal} \"{}\": {said}", g.words.text),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        Ok((event(&g.project, now, body, None), coordinator))
    }

    /// "Put under a goal", and off it.
    fn press_task(
        &mut self,
        task: &str,
        goal: Option<&str>,
        press: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        let Some(t) = self.state.tasks.get(task) else {
            return Err(Reject::BadRequest(format!("no task {task}")).into());
        };
        let old = self.state.goal_of(t).map(str::to_string);
        if old.as_deref() == goal {
            return Err(conflict("the task is there already"));
        }
        let Some(told) = goal.map(str::to_string).or(old) else {
            return Err(conflict("the task is under no goal"));
        };
        self.refuses_held(&told)?;
        let named = (t.own_title(task)).map_or(task.to_string(), |x| format!("\"{x}\""));
        let said = match goal {
            Some(_) => format!("put {named} under it"),
            None => format!("took {named} off it"),
        };
        let events = vec![hang(&t.project, task, goal, now)];
        let no = "no open goal to put it under";
        let coordinator = self.write_goals(press, &told, &said, events, false, now, no)?;
        Ok(answer(now, coordinator))
    }

    fn book(&self) -> Result<&Book, Refused> {
        self.book.read().map_err(|why| conflict(&why))
    }

    fn press_strike(
        &mut self,
        note: &str,
        press: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        if !self.book()?.can_strike(note) {
            let why = self.book()?.in_the_way(note, false);
            let refused = because("only a note that holds can be struck out", why);
            return Err(conflict(&refused));
        }
        let strike = Known::DecisionStruck(DecisionStruck { said: None });
        let (to, strike) = self.write_on(note, note, strike, "struck out", press, now)?;
        // It does not come back as new with an Undo.
        self.clear_notes(&[note.to_string()])?;
        let mut answer = told(now, to);
        answer["strike"] = json!(strike);
        Ok(answer)
    }

    fn press_undo(
        &mut self,
        strike: &str,
        press: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        let book = self.book()?;
        let struck =
            |e: &Entry| matches!(&e.standing, Standing::Struck { strike: s, .. } if s == strike);
        let Some((note, _)) = book.entries.iter().find(|(_, e)| struck(e)) else {
            return Err(conflict("there is nothing to take back"));
        };
        let note = note.clone();
        if !book.can_undo(&note) {
            let changed = book.entries.get(&note).and_then(|e| e.changes.as_deref());
            let why = book.in_the_way(changed.unwrap_or_default(), false);
            return Err(conflict(&because("what it changed no longer holds", why)));
        }
        let restored = Known::DecisionRestored(DecisionRestored {});
        let (to, _) = self.write_on(
            &note,
            strike,
            restored,
            "took back the strike of",
            press,
            now,
        )?;
        Ok(told(now, to))
    }

    fn press_seen(&mut self, notes: &[String], now: DateTime<Utc>) -> Result<Value, Refused> {
        for note in notes {
            let is_note = (self.book()?.entries.get(note)).is_some_and(|e| e.kind != Kind::Answer);
            if !is_note {
                return Err(Reject::BadRequest(format!("no note {note}")).into());
            }
        }
        self.clear_notes(notes)?;
        Ok(json!({ "now": now }))
    }

    /// The answer a lead gave was the person's to give: `decision.claimed` on it, and a tell to
    /// the lead who decided and to the project lead, the coordinator where both are gone. It is
    /// a `DECIDE`: it stops work, so it rings at once, and no merge brake reads it. It undoes
    /// nothing by itself. `on` is
    /// [`crate::writers::WRITERS_ON`].
    fn press_claim(
        &mut self,
        ask: &str,
        words: Option<&str>,
        press: &str,
        now: DateTime<Utc>,
        on: bool,
    ) -> Result<Value, Refused> {
        if !on {
            return Err(conflict("this release does not write that yet"));
        }
        let words = words.map(str::trim).filter(|w| !w.is_empty());
        if words.is_some_and(|w| w.chars().count() > MAX_WORDS) {
            return Err(conflict(&format!(
                "that is longer than {MAX_WORDS} characters: say it shorter and press Send"
            )));
        }
        let answered = self.state.asks.get(ask).and_then(|a| match a {
            AskState::Answered(a) => Some(a),
            _ => None,
        });
        let Some((a, by, re)) = answered.and_then(|a| Some((a, a.by.clone()?, a.event.clone()?)))
        else {
            return Err(conflict("this answer is not kept any more"));
        };
        if a.claimed_at.is_some() {
            return Err(conflict("you said that of this decision already"));
        }
        let project = a.ask.project.clone();
        let want = match words {
            Some(words) => format!(
                "What they want: {words}. Do not start more on the old decision; change it to \
                 that, or bring them the choice as a card."
            ),
            None => "Leave it as you decided; the next time bring them the choice as a card."
                .to_string(),
        };
        let text = format!(
            "The person says this decision was theirs to make: {}. {want}",
            a.ask.question
        );
        let lead = self.state.project_lead(&project).filter(|l| *l != by);
        let mut to: Vec<String> = [Some(by.as_str()), lead.as_deref()]
            .into_iter()
            .flatten()
            .filter(|a| self.state.agent_gone(a, now).is_none())
            .map(str::to_string)
            .collect();
        if to.is_empty() {
            to.push(crate::event::COORDINATOR.into());
        }
        let claimed = Known::DecisionClaimed(crate::event::DecisionClaimed {
            words: words.map(str::to_string),
        });
        let mut events = vec![checked(event(&project, now, claimed, Some(&re)))?];
        for to in &to {
            let tell = Known::MsgSent(MsgSent {
                to: to.clone(),
                kind: "DECIDE".into(),
                reference: format!("{PRESS_REF}{press}"),
                text: text.clone(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            events.push(checked(event(&project, now, tell, Some(&re)))?);
        }
        self.append_all(events)?;
        Ok(told(now, to))
    }

    /// Writes `goal.linked` as the person.
    fn press_link(
        &mut self,
        goal: &str,
        url: &str,
        title: Option<&str>,
        source: bool,
        now: DateTime<Utc>,
        on: bool,
    ) -> Result<Value, Refused> {
        if !on {
            return Err(conflict("this release does not write that yet"));
        }
        let Some(g) = self.state.goals.get(goal) else {
            return Err(Reject::BadRequest(format!("no goal {goal}")).into());
        };
        let url = url.trim();
        if !web_address(url) {
            return Err(conflict("a link is an http:// or https:// address"));
        }
        if g.links.len() >= MAX_LINKS && !g.links.iter().any(|l| l.url == url) {
            return Err(conflict("this goal has as many links as it can"));
        }
        let project = g.project.clone();
        let linked = Known::GoalLinked(crate::event::GoalLinked {
            goal: goal.into(),
            url: url.into(),
            title: (title.map(str::trim))
                .filter(|t| !t.is_empty())
                .map(Into::into),
            role: match source {
                true => LinkRole::Source,
                false => LinkRole::Related,
            },
            removed: false,
        });
        self.append_all(vec![checked(event(&project, now, linked, None))?])?;
        Ok(json!({ "now": now }))
    }

    /// The proposal `name`, where the switch is on.
    fn proposal_of(&self, name: &str, on: bool) -> Result<&WorkProposal, Refused> {
        if !on {
            return Err(conflict("this release does not write that yet"));
        }
        (self.state.proposals.get(name))
            .ok_or_else(|| conflict("there is no such proposal: reload the page"))
    }

    /// Who hears of a press on a proposal that `by` made: they, by the name they run under, or
    /// nobody where they are gone.
    fn proposer(&self, by: &str, now: DateTime<Utc>) -> Option<String> {
        Some(self.state.running_now(by)).filter(|a| self.state.agent_gone(a, now).is_none())
    }

    /// "No": `proposal.declined` as the person, and a tell to who proposed it.
    fn press_no(
        &mut self,
        name: &str,
        press: &str,
        now: DateTime<Utc>,
        on: bool,
    ) -> Result<Value, Refused> {
        let p = self.proposal_of(name, on)?;
        if p.state != WorkProposalState::Made {
            return Err(conflict(
                "this proposal is decided already: see \"Decided\" in its project",
            ));
        }
        let project = p.project.clone();
        let body = Known::ProposalDeclined(crate::event::ProposalDeclined {
            proposal: name.into(),
            why: None,
        });
        let mut events = vec![checked(event(&project, now, body, None))?];
        let mut to = Vec::new();
        if let Some((agent, text)) = self.state.proposal_tell(name, false, "the operator", now) {
            let tell = fyi(agent.clone(), press, text);
            events.push(checked(event(&project, now, tell, None))?);
            to.push(agent);
        }
        self.append_all(events)?;
        Ok(told(now, to))
    }

    /// "Start it as a goal": the goal, with the person's yes, and the acceptance that names it,
    /// both or neither. A press on one that is started already is answered with that goal,
    /// `already`, and writes nothing.
    fn press_start(
        &mut self,
        name: &str,
        (text, known): (Option<&str>, Option<&str>),
        press: &str,
        now: DateTime<Utc>,
        on: bool,
    ) -> Result<Value, Refused> {
        let p = self.proposal_of(name, on)?;
        match &p.state {
            WorkProposalState::Made => {}
            WorkProposalState::Accepted { goal: Some(id), .. } => {
                let Some(g) = self.state.goals.get(id) else {
                    return Err(conflict(
                        "the goal it was started as is gone: reload the page",
                    ));
                };
                if matches!(g.phase(), GoalPhase::Dropped { .. }) {
                    return Err(conflict(
                        "it was started and the goal is dropped: see \"Decided\" in its project",
                    ));
                }
                let mut answer = json!({ "now": now, "goal": id, "text": g.words.text });
                // Pressed by this very press before a restart, it is the person's own start.
                let own = self
                    .store
                    .mentions_newest(&format!("{PRESS_REF}{press}"), EVENTS_SEARCHED);
                if !matches!(own, Ok(true)) {
                    answer["already"] = json!(true);
                }
                return Ok(answer);
            }
            _ => {
                return Err(conflict(
                    "this proposal is decided already: see \"Decided\" in its project",
                ));
            }
        }
        let text = text.unwrap_or(&p.text).trim().to_string();
        if text.is_empty() {
            return Err(conflict("a goal needs words: write what should be true"));
        }
        let (project, by) = (p.project.clone(), p.by.clone());
        let goal = self.free_goal_id(&text);
        let created = Known::GoalCreated(GoalCreated {
            goal: goal.clone(),
            project: project.clone(),
            text: text.clone(),
            known: (known.map(str::trim).filter(|k| !k.is_empty())).map(str::to_string),
            proposed: false,
        });
        if over_goal_limit(&created).is_some() {
            return Err(conflict(
                "these words are too long for a goal: shorten them",
            ));
        }
        if let Some(why) = self.state.refuses_goal(&created) {
            return Err(Reject::Conflict(why).into());
        }
        let accepted = Known::ProposalAccepted(crate::event::ProposalAccepted {
            said: None,
            proposal: name.into(),
            goal: Some(goal.clone()),
            task: None,
        });
        let mut events = vec![
            checked(event(&project, now, created, None))?,
            checked(event(&project, now, accepted, None))?,
        ];
        // The coordinator hands it out; who proposed it hears the answer. One tell each.
        let coordinator = self.state.coordinator().map(str::to_string);
        let proposer = self
            .proposer(&by, now)
            .filter(|a| coordinator.as_ref() != Some(a));
        let mut told_to = Vec::new();
        let hands = format!(
            "the operator started proposal {name} as {goal} in {project}: \"{}\". It is accepted: \
             give it a lead, and ask for no further yes.",
            start_of(&text)
        );
        let mut tells = vec![(crate::event::COORDINATOR.to_string(), hands)];
        if let Some(agent) = proposer {
            let heard = format!(
                "the operator started your proposal {name} as {goal} in {project}. The \
                 coordinator gives it a lead."
            );
            tells.push((agent, heard));
        }
        for (to, said) in tells {
            events.push(checked(event(
                &project,
                now,
                fyi(to.clone(), press, said),
                None,
            ))?);
            told_to.push(to);
        }
        self.append_all(events)?;
        let mut answer = told(now, told_to);
        answer["goal"] = json!(goal);
        answer["text"] = json!(text);
        Ok(answer)
    }

    /// "Drop the goal" after a start: the goal is dropped, while no lead has it and no task is under it.
    /// The proposal stays accepted: the table has no way back.
    fn press_unstart(
        &mut self,
        name: &str,
        press: &str,
        now: DateTime<Utc>,
        on: bool,
    ) -> Result<Value, Refused> {
        let p = self.proposal_of(name, on)?;
        let WorkProposalState::Accepted { goal: Some(id), .. } = &p.state else {
            return Err(conflict("this proposal was not started as a goal"));
        };
        let (id, by) = (id.clone(), p.by.clone());
        let Some(g) = self.state.goals.get(&id) else {
            return Err(conflict("the goal is gone: reload the page"));
        };
        if matches!(g.phase(), GoalPhase::Dropped { .. }) {
            return Ok(json!({ "now": now, "goal": id, "duplicate": true }));
        }
        if let Some(lead) = g.answers().lead() {
            let lead = lead.rsplit('/').next().unwrap_or(lead);
            return Err(conflict(&format!(
                "{lead} has the goal already: open it to give it up"
            )));
        }
        if (self.state.tasks.values())
            .any(|t| !t.state().is_terminal() && self.state.goal_of(t) == Some(id.as_str()))
        {
            return Err(conflict(
                "work is under the goal already: open it to give it up",
            ));
        }
        let project = g.project.clone();
        let dropped = Known::GoalClosed(GoalClosed {
            goal: id.clone(),
            outcome: GoalOutcome::Dropped,
            why: None,
        });
        if let Some(why) = self.state.refuses_goal(&dropped) {
            return Err(Reject::Conflict(why).into());
        }
        let mut events = vec![checked(event(&project, now, dropped, None))?];
        let coordinator = self.state.coordinator().map(str::to_string);
        let proposer = self
            .proposer(&by, now)
            .filter(|a| coordinator.as_ref() != Some(a));
        let said = format!(
            "the operator dropped {id}, started a moment ago: give it to nobody. \
             Proposal {name} stays decided."
        );
        let mut told_to = Vec::new();
        for to in std::iter::once(crate::event::COORDINATOR.to_string()).chain(proposer) {
            events.push(checked(event(
                &project,
                now,
                fyi(to.clone(), press, said.clone()),
                None,
            ))?);
            told_to.push(to);
        }
        self.append_all(events)?;
        let mut answer = told(now, told_to);
        answer["goal"] = json!(id);
        Ok(answer)
    }

    /// The names of the projects the goals page shows.
    fn page_projects(&self, now: DateTime<Utc>) -> Vec<String> {
        let board = super::board(&self.state, &Default::default(), None, now);
        board.projects.into_iter().map(|p| p.name).collect()
    }

    /// Writes `lead.project` as the person. Only the signed-in board reaches it: a command writes
    /// through `/events`, which takes no person's event.
    fn press_lead(
        &mut self,
        project: &str,
        lead: Option<&str>,
        press: &str,
        now: DateTime<Utc>,
        on: bool,
    ) -> Result<Value, Refused> {
        if !on {
            return Err(conflict("this release does not write that yet"));
        }
        let project = project_named(project)?;
        let connected = (self.machine_dir.as_deref())
            .is_some_and(|dir| super::rules::connected(dir, project).is_some());
        if !connected && !self.page_projects(now).iter().any(|p| p == project) {
            return Err(conflict("the hub has no such project"));
        }
        let lead = lead.map(|l| self.state.running_now(l));
        let was = self.state.project_lead(project);
        // Before the checks: a window saved as it opened changes nothing, whoever it names.
        if was == lead {
            return Ok(json!({ "now": now }));
        }
        if let Some(lead) = &lead {
            (self.state.refuses_project_lead(lead, now)).map_err(|why| conflict(&why))?;
        }
        let tells = self.state.lead_tells(
            project,
            was.as_deref(),
            lead.as_deref(),
            "the operator",
            now,
        );
        let named = Known::ProjectLead(crate::event::ProjectLead {
            project: project.into(),
            lead,
        });
        let mut events = vec![checked(event(project, now, named, None))?];
        let mut to = Vec::new();
        for (agent, text) in tells {
            events.push(checked(event(
                project,
                now,
                fyi(agent.clone(), press, text),
                None,
            ))?);
            to.push(agent);
        }
        self.append_all(events)?;
        Ok(told(now, to))
    }

    /// Writes `project.ordered` as the person, so that the order the window showed holds.
    fn press_order(
        &mut self,
        wanted: &[String],
        now: DateTime<Utc>,
        on: bool,
    ) -> Result<Value, Refused> {
        if !on {
            return Err(conflict("this release does not write that yet"));
        }
        let page = self.page_projects(now);
        let mut was = self.state.projects_standing(&page);
        let mut named = wanted.to_vec();
        was.sort();
        named.sort();
        if was != named {
            return Err(conflict("the projects changed; look again"));
        }
        let mut events = Vec::new();
        for project in self.state.project_moves(wanted) {
            let last = Known::ProjectOrdered(crate::event::ProjectOrdered {
                said: None,
                project: project.clone(),
                before: None,
            });
            events.push(checked(event(project, now, last, None))?);
        }
        if !events.is_empty() {
            self.append_all(events)?;
        }
        Ok(json!({ "now": now }))
    }

    fn press_place(
        &mut self,
        goal: Option<&str>,
        task: Option<&str>,
        up: bool,
        past: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        let changed = || conflict("the order changed; look again");
        let state = &self.state;
        let queue = goals_in_queue(state);
        let project = |goal: &str| state.goals.get(goal).map_or("", |g| g.project.as_str());
        // What the page draws as one list: the goals, or a goal's tasks that nobody has begun.
        let (moved, list): (&str, Vec<&str>) = match (goal, task) {
            (Some(goal), None) => (goal, queue.iter().map(|(id, _)| *id).collect()),
            (None, Some(task)) => {
                let Some((_, tasks)) = queue.iter().find(|(_, t)| t.contains(&task)) else {
                    return Err(changed());
                };
                let is_free = |id: &&str| {
                    let t = state.tasks.get(*id);
                    t.and_then(|t| state.task_row(id, t)) == Some(TaskRow::NotStarted)
                };
                (task, tasks.iter().copied().filter(is_free).collect())
            }
            _ => return Err(Reject::BadRequest("name a goal or a task".into()).into()),
        };
        let Some(at) = list.iter().position(|id| *id == moved) else {
            return Err(changed());
        };
        let beside = if up { at.checked_sub(1) } else { Some(at + 1) };
        if beside.and_then(|i| list.get(i)) != Some(&past) {
            return Err(changed());
        }
        let same_place = |other: &str| {
            goal.is_none() || project_at(state, project(other)) == project_at(state, project(moved))
        };
        if !same_place(past) {
            return Err(conflict(
                "projects stand in their own order first; change it there",
            ));
        }
        // Down, with nothing left to stand before: what was below goes above instead.
        let (id, before) = if up {
            (moved, past)
        } else {
            match list.get(at + 2).filter(|next| same_place(next)) {
                Some(next) => (moved, *next),
                None => (past, moved),
            }
        };
        let e = match goal {
            Some(_) => {
                let body = Known::GoalOrdered(GoalOrdered {
                    said: None,
                    goal: id.into(),
                    before: Some(before.into()),
                });
                event(project(id), now, body, None)
            }
            None => {
                let body = Known::TaskOrdered(TaskOrdered {
                    before: Some(before.into()),
                });
                let of = state.tasks.get(id).map_or("", |t| t.project.as_str());
                let mut e = event(of, now, body, None);
                e.task = Some(id.into());
                e
            }
        };
        let e = checked(e)?;
        if let Some(why) = state.refuses_order(&e) {
            return Err(conflict(&why));
        }
        self.append_all(vec![e])?;
        Ok(json!({ "now": now }))
    }

    fn press_tell(
        &mut self,
        note: &str,
        words: &str,
        press: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        let book = self.book()?;
        let Some(e) = book.entries.get(note) else {
            return Err(Reject::BadRequest(format!("no note {note}")).into());
        };
        if !matches!(e.standing, Standing::Struck { .. }) {
            return Err(conflict(
                "only a note you said is wrong takes what is right",
            ));
        }
        let length = words.trim().chars().count();
        if length == 0 || length > MAX_WORDS {
            let why = format!("say it in 1 to {MAX_WORDS} characters");
            return Err(Reject::BadRequest(why).into());
        }
        let wrong = e.words.clone();
        let what = with(
            "says what is right in place of what was written down as theirs",
            Some(words),
        );
        let (project, to, _) = self.those_who_go_by(note, now)?;
        let text = format!("the operator {what}\nNot: \"{wrong}\"");
        let mut events = Vec::new();
        for to in &to {
            let tell = fyi(to.clone(), press, text.clone());
            events.push(checked(event(&project, now, tell, None))?);
        }
        self.append_all(events)?;
        Ok(told(now, to))
    }

    fn press_is_decision(
        &mut self,
        answer_id: &str,
        press: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        let book = self.book()?;
        if (book.entries.get(answer_id)).is_some_and(|e| e.mark.is_decision()) {
            return Err(conflict("it is a decision already"));
        }
        (book.marked(&self.state, &board_operator(), answer_id, true)).map_err(conflict)?;
        let mark = Known::AnswerMarked(AnswerMarked { decision: true });
        let what = "said it is a decision";
        let (to, _) = self.write_on(answer_id, answer_id, mark, what, press, now)?;
        Ok(told(now, to))
    }

    /// Writes `body` on the decision `note`, and tells who asked or wrote it down and its goal's
    /// lead, the coordinator where neither can hear. Whether the coordinator alone was told.
    fn write_on(
        &mut self,
        note: &str,
        re: &str,
        body: Known,
        what: &str,
        press: &str,
        now: DateTime<Utc>,
    ) -> Result<(Vec<String>, String), Refused> {
        let (project, to, _) = self.those_who_go_by(note, now)?;
        let Some(e) = self.book()?.entries.get(note) else {
            return Err(Reject::BadRequest(format!("no note {note}")).into());
        };
        let theirs = e.asker.as_deref().unwrap_or(&e.by).to_string();
        let theirs = self.state.current(&theirs).to_string();
        let (words, wrote) = (e.words.clone(), e.kind != Kind::Answer);
        let written = checked(event(&project, now, body, Some(re)))?;
        let id = written.id.clone();
        let mut events = vec![written];
        for to in &to {
            let text = said(what, &words, wrote, *to == theirs);
            events.push(checked(event(
                &project,
                now,
                fyi(to.clone(), press, text),
                None,
            ))?);
        }
        self.append_all(events)?;
        Ok((to, id))
    }

    /// Who hears of a press on the decision `note`: who wrote it down or asked for it, and its
    /// goal's lead, else the coordinator (`true`); with the project it is of.
    fn those_who_go_by(
        &mut self,
        note: &str,
        now: DateTime<Utc>,
    ) -> Result<(String, Vec<String>, bool), Refused> {
        self.book()?;
        let Some(book) = self.book.get() else {
            return Err(conflict("reading the log"));
        };
        let Some(e) = book.entries.get(note) else {
            return Err(Reject::BadRequest(format!("no note {note}")).into());
        };
        let project = book.project_of(&self.state, e).to_string();
        let lead = Book::goal_of(&self.state, e)
            .and_then(|g| self.state.goals.get(g))
            .and_then(|g| g.answers().lead());
        // An answer is its asker's to hear of, a note its writer's.
        let theirs = e.asker.as_deref().unwrap_or(&e.by);
        let to: BTreeSet<&str> = [Some(theirs), lead]
            .into_iter()
            .flatten()
            .map(|a| self.state.current(a))
            .filter(|a| self.state.agent_gone(a, now).is_none())
            .collect();
        let coordinator = to.is_empty();
        let mut to: Vec<String> = to.into_iter().map(str::to_string).collect();
        if coordinator {
            to.push(crate::event::COORDINATOR.into());
        }
        Ok((project, to, coordinator))
    }

    /// An unused `goal:<slug>` after the first words of `text`.
    fn free_goal_id(&self, text: &str) -> String {
        let words = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .take(5)
            .map(str::to_ascii_lowercase);
        let mut slug = words.collect::<Vec<_>>().join("-");
        slug.truncate(40);
        if slug.is_empty() {
            slug = "goal".into();
        }
        let mut id = format!("goal:{slug}");
        let mut n = 1;
        while self.state.goals.contains_key(&id) {
            n += 1;
            id = format!("goal:{slug}-{n}");
        }
        id
    }

    /// "Move" under a sent text: the tasks given for it go to another goal or to none. A goal
    /// the text made itself is dropped, while it holds nothing else and no one has changed it.
    fn press_given(
        &mut self,
        given: &str,
        to: &To,
        press: &str,
        now: DateTime<Utc>,
    ) -> Result<Value, Refused> {
        let Some(work) = self.state.given_work.get(given) else {
            return Err(Reject::BadRequest(format!("no sent text {given}")).into());
        };
        // Every task made of the text, and those of them still open: only an open one moves.
        let all: BTreeSet<&str> = (work.agents.values())
            .flat_map(|linked| &linked.tasks)
            .map(String::as_str)
            .collect();
        let tasks: BTreeSet<&str> = (all.iter().copied())
            .filter(|t| (self.state.tasks.get(*t)).is_some_and(|t| !t.state().is_terminal()))
            .collect();
        let current = self.state.goal_of_given(given);
        let own = current.and_then(|(goal, made)| made.then(|| goal.to_string()));
        let reached = own.as_deref().filter(|g| {
            let g = self.state.goals.get(*g);
            g.is_some_and(|g| matches!(g.phase(), GoalPhase::Reached { .. }))
        });
        if let Some(goal) = reached {
            return Err(conflict(&format!("{goal} is reached")));
        }
        let made = match to {
            To::New { new } => Some((
                self.free_goal_id(&work.text),
                project_named(new)?.to_string(),
            )),
            _ => None,
        };
        let to = match to {
            To::Goal { goal } => Some(goal.as_str()),
            To::New { .. } => made.as_ref().map(|m| m.0.as_str()),
            To::Word(None_::None) => None,
        };
        if to.is_some() && to == current.map(|c| c.0) {
            return Err(conflict("it is under that goal already"));
        }
        // With no task to carry it, the text is only in its own goal: dropping that for another
        // goal, or for a new one in the same project, would lose it.
        let own_project = (own.as_deref()).and_then(|g| self.state.goals.get(g));
        let lost = match (to, &made) {
            (_, Some((_, project))) => own_project.is_some_and(|g| g.project == *project),
            (Some(_), None) => true,
            (None, None) => own.is_none(),
        };
        if tasks.is_empty() && lost {
            return Err(conflict(if all.is_empty() {
                "No task has been made of it yet"
            } else {
                "every task made of it has ended: there is nothing to move"
            }));
        }
        let mut events = Vec::new();
        if let Some((goal, project)) = &made {
            let d = GoalCreated {
                goal: goal.clone(),
                project: project.clone(),
                text: work.text.trim().to_string(),
                known: None,
                proposed: false,
            };
            if over_goal_limit(&Known::GoalCreated(d.clone())).is_some() {
                return Err(conflict(
                    "the sent text is too long to be a goal's words: write the goal yourself",
                ));
            }
            events.push(event(project, now, Known::GoalCreated(d), Some(given)));
        }
        for task in &tasks {
            let Some(t) = self.state.tasks.get(*task) else {
                continue;
            };
            if self.state.goal_of(t) != to {
                events.push(hang(&t.project, task, to, now));
            }
        }
        if let Some(own) = &own {
            self.refuses_held(own)?;
            let Some(g) = self.state.goals.get(own) else {
                return Err(conflict("the goal is gone"));
            };
            let others: Vec<&str> = (self.state.tasks.iter())
                .filter(|(id, t)| {
                    // A finished task of the text stays under the dropped goal, as history.
                    self.state.goal_of(t) == Some(own) && !all.contains(id.as_str())
                })
                .map(|(_, t)| t.title.as_str())
                .collect();
            if !others.is_empty() {
                return Err(conflict(&format!(
                    "{own} holds more than this text's tasks: {}",
                    others.join("; ")
                )));
            }
            if g.words.version != 1 {
                return Err(conflict(&format!("the words of {own} were changed since")));
            }
            if !g.phase().ended() {
                let d = GoalClosed {
                    goal: own.clone(),
                    outcome: GoalOutcome::Dropped,
                    why: None,
                };
                events.push(event(&g.project, now, Known::GoalClosed(d), None));
            }
        }
        let Some(told) = to
            .map(str::to_string)
            .or(own)
            .or_else(|| current.map(|c| c.0.into()))
        else {
            return Err(conflict("it is under no goal"));
        };
        self.refuses_held(&told)?;
        let said = match to {
            Some(goal) => format!("moved the work of a sent text to {goal}"),
            None => "moved the work of a sent text off its goal".into(),
        };
        let no = "that goal takes no work";
        let coordinator = self.write_goals(press, &told, &said, events, false, now, no)?;
        Ok(answer(now, coordinator))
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
        self.board_cache = [None, None, None];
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
                let said = "\"Not a goal\": dropped it";
                let written =
                    self.write_goals(&held.press, &goal, said, vec![e], false, now, "not taken");
                if let Err(e) = written {
                    // A failed write is tried again at the next poll. A refusal would be the
                    // same every time: dropped, so that it does not hold the goal for ever.
                    let again = matches!(e.why, Reject::Internal(_));
                    self.complain(format_args!(
                        "\"Not a goal\" of {goal} (press {}) was not written{}: {:?}",
                        held.press,
                        if again { "" } else { " and is dropped" },
                        e.why
                    ));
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
