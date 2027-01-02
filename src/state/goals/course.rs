//! A goal's stages (#3035): the person is interviewed, says yes to a summary, and only then does
//! work start. `Course` is one value beside the phase, as `Answers` is, with `Course::next` its
//! table. What may not start before the yes, or while the goal is paused, is `State::goal_locked`;
//! every door asks it through `State::refuses_locked`.

use super::*;
use crate::event::{
    Envelope, GoalRoundAnswered, GoalRoundAsked, GoalSummedUp, Question, RoundAnswer, Stage,
    WorkflowMode,
};

/// The event and its goal, where the hub may owe something of its own after it.
fn followed(e: &Event) -> Option<(&Known, &String)> {
    let crate::event::Body::Known(k) = &e.body else {
        return None;
    };
    let goal = match k {
        Known::GoalCreated(d) => &d.goal,
        Known::GoalAccepted(d) => &d.goal,
        Known::GoalRoundAsked(d) => &d.goal,
        Known::GoalRoundAnswered(d) => &d.goal,
        Known::GoalWorkflow(d) => &d.goal,
        Known::GoalSummedUp(d) => &d.goal,
        Known::GoalUnderstood(d) => &d.goal,
        Known::GoalPaused(d) => &d.goal,
        Known::GoalResumed(d) => &d.goal,
        // A goal asked to be closed shows nothing to answer, and one returned shows it again.
        Known::GoalCloseProposed(d) => &d.goal,
        Known::GoalReturned(d) => &d.goal,
        _ => return None,
    };
    Some((k, goal))
}

/// Whether `State::stage_follows` has to look at `e`.
pub fn stage_followed(e: &Event) -> bool {
    followed(e).is_some()
}

/// The words of the wait a round stands for, before its number.
const ROUND_WAIT: &str = "Questions on the board: round ";
/// The words of the wait a summary stands for.
const SUMMARY_WAIT: &str = "The summary on the board waits for your yes";

/// How many "Start without questions" presses are kept.
const MAX_NO_QUESTIONS: usize = 200;

/// Whether a goal has stages, where it stands in them, and whether it is paused there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Course {
    /// No stages: the goal works as one did before them.
    #[default]
    None,
    Active {
        at: Step,
    },
    Paused {
        /// The stage it left and comes back to.
        at: Step,
        by: String,
        /// A lead of the goal paused it: its lead, also a new one, may resume.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        by_lead: bool,
        why: String,
        ends: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<DateTime<Utc>>,
        /// When it was paused. `None`: a pause written by a program that kept none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<DateTime<Utc>>,
    },
}

/// A stage. Each holds only its own data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Step {
    /// The project is chosen; the lead has asked nothing yet.
    Placed,
    Interview {
        /// The round that waits for answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<Box<Round>>,
    },
    Summary {
        /// The `goal.summed_up`.
        id: String,
        means: String,
        reached_when: String,
        form: String,
        not_wanted: String,
        risks: String,
    },
    Understood {
        /// The `goal.understood`.
        yes: String,
    },
    Design {
        since: DateTime<Utc>,
    },
    Architecture {
        since: DateTime<Utc>,
    },
    Breakdown {
        since: DateTime<Utc>,
    },
    Work {
        since: DateTime<Utc>,
    },
}

/// The open round. The closed ones and their answers are read from the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Round {
    /// The `goal.round_asked`.
    pub id: String,
    pub number: u32,
    pub questions: Vec<Question>,
    /// In the order of the questions, one for each that has one; a later answer replaces an
    /// earlier one until the round closes. A list: a map keyed by number does not read back
    /// from inside the tagged enums above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<Given>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Given {
    pub answer: RoundAnswer,
    pub via: String,
    pub by: String,
    pub at: DateTime<Utc>,
}

/// The round with `d`'s answers taken. `None` inside: it is closed.
fn answered(
    round: &Round,
    d: &GoalRoundAnswered,
    by: &str,
    at: DateTime<Utc>,
) -> Result<Option<Box<Round>>, &'static str> {
    let mut round = Box::new(round.clone());
    if d.answers.is_empty() && !d.rest_as_recommended {
        return Err("it answers nothing");
    }
    let give = |round: &mut Round, answer: RoundAnswer| {
        let given = Given {
            answer,
            via: d.via.clone(),
            by: by.to_string(),
            at,
        };
        match (round.answers).binary_search_by_key(&given.answer.q, |g| g.answer.q) {
            Ok(i) => round.answers[i] = given,
            Err(i) => round.answers.insert(i, given),
        }
    };
    for a in &d.answers {
        let Some(question) = round.questions.iter().find(|q| q.q == a.q) else {
            return Err("the round has no such question");
        };
        let own = a.words.as_deref().is_some_and(|w| !w.trim().is_empty());
        if a.as_recommended == (own || !a.picked.is_empty()) {
            return Err("an answer is the recommendation, or what was picked and written");
        }
        if a.picked.len() > 1 && !question.several {
            return Err("that question takes one option");
        }
        if a.picked.iter().any(|p| !question.options.contains(p)) {
            return Err("the question has no such option");
        }
        give(&mut round, a.clone());
    }
    if d.rest_as_recommended {
        let open: Vec<u32> = (round.questions.iter())
            .map(|q| q.q)
            .filter(|q| round.answers.iter().all(|g| g.answer.q != *q))
            .collect();
        for q in open {
            let answer = RoundAnswer {
                q,
                picked: Vec::new(),
                words: None,
                as_recommended: true,
            };
            give(&mut round, answer);
        }
    }
    // One for each question, and none for anything else.
    let closed = round.answers.len() == round.questions.len();
    Ok((!closed).then_some(round))
}

/// Why these are no round of questions.
fn bad_round(d: &GoalRoundAsked) -> Option<&'static str> {
    let empty = |s: &str| s.trim().is_empty();
    if d.questions.is_empty() {
        return Some("a round needs a question");
    }
    for (n, q) in (1..).zip(&d.questions) {
        if q.q != n {
            return Some("the questions are numbered 1, 2, ... in their order");
        }
        if empty(&q.title) || empty(&q.text) {
            return Some("a question needs a title and a text");
        }
        if q.recommended.is_empty() || q.recommended.iter().any(|r| empty(r)) {
            return Some("a question needs a recommended answer");
        }
        if q.recommended.len() > 1 && !q.several {
            return Some("a question that takes one answer recommends one");
        }
        if !q.options.is_empty() && q.recommended.iter().any(|r| !q.options.contains(r)) {
            return Some("what is recommended is one of the options");
        }
    }
    None
}

/// One event of a goal's stages, as the table takes it.
#[derive(Debug, Clone, Copy)]
pub enum CourseEvent<'a> {
    /// `goal.workflow`. `quoted`: it carries the person's words. `hub`: the hub writes it.
    Workflow {
        mode: WorkflowMode,
        quoted: bool,
        hub: bool,
    },
    Ask(&'a GoalRoundAsked),
    Answer {
        re: &'a str,
        d: &'a GoalRoundAnswered,
    },
    SumUp(&'a GoalSummedUp),
    Yes {
        re: &'a str,
    },
    Stage {
        to: Stage,
        why: Option<&'a str>,
    },
    Pause {
        why: &'a str,
        ends: &'a str,
        until: Option<DateTime<Utc>>,
    },
    Resume,
}

/// Who and when.
#[derive(Debug, Clone, Copy)]
pub struct Move<'a> {
    pub by: By,
    pub actor: &'a str,
    pub id: &'a str,
    pub at: DateTime<Utc>,
}

impl Step {
    /// `None` inside: understood, before the named stages. `None`: not yet understood.
    fn passed(&self) -> Option<Option<Stage>> {
        match self {
            Self::Understood { .. } => Some(None),
            Self::Design { .. } => Some(Some(Stage::Design)),
            Self::Architecture { .. } => Some(Some(Stage::Architecture)),
            Self::Breakdown { .. } => Some(Some(Stage::Breakdown)),
            Self::Work { .. } => Some(Some(Stage::Work)),
            _ => None,
        }
    }

    /// What waited for somebody when the goal ended is gone.
    fn end(&mut self) {
        match self {
            Self::Interview { round } => *round = None,
            Self::Summary { .. } => *self = Self::Interview { round: None },
            _ => {}
        }
    }

    /// The stage in the words the person reads.
    fn called(&self) -> &'static str {
        match self {
            Self::Placed => "waits for its lead",
            Self::Interview { .. } => "Questions to you",
            Self::Summary { .. } => "Your yes to the summary",
            Self::Understood { .. } => "Understood",
            Self::Design { .. } => "Design",
            Self::Architecture { .. } => "Architecture",
            Self::Breakdown { .. } => "Breakdown",
            Self::Work { .. } => "Work",
        }
    }
}

fn hub() -> Actor {
    Actor {
        kind: ActorKind::Hub,
        id: "hub".into(),
    }
}

/// What ends or opens a stage's wait on `goal` as it stands now: a wait on the person stands
/// exactly while there is something to answer, not while the goal is paused or asked to be closed,
/// as the hub would refuse the answer.
fn stage_waits(
    goal: &str,
    g: &Goal,
    write: &impl Fn(&Actor, Known) -> Envelope<Known>,
) -> Vec<Event> {
    let wanted = match &g.course {
        _ if g.phase != GoalPhase::Open => None,
        Course::Active {
            at: Step::Interview { round: Some(r) },
        } => Some(format!("{ROUND_WAIT}{}", r.number)),
        Course::Active {
            at: Step::Summary { .. },
        } => Some(SUMMARY_WAIT.to_string()),
        _ => None,
    };
    let mut out = Vec::new();
    let mut stands = false;
    for (wait, w) in &g.waits {
        if !is_stage_wait(&w.what) {
            continue;
        }
        if wanted.as_deref() == Some(w.what.as_str()) {
            stands = true;
        } else {
            let body = Known::GoalWaitEnded(crate::event::GoalWaitEnded {});
            out.push(write(&hub(), body).re(wait.clone()).into_event());
        }
    }
    // In its lead's name: an older fold takes a wait from nobody else.
    if let (Some(what), Some(lead), false) = (wanted, g.answers.lead(), stands) {
        let lead = Actor {
            kind: ActorKind::Agent,
            id: lead.to_string(),
        };
        let body = Known::GoalWaitAdded(crate::event::GoalWaitAdded {
            goal: goal.to_string(),
            what,
            on: "operator".into(),
            pr: None,
            since: None,
        });
        out.push(write(&lead, body).into_event());
    }
    out
}

/// Whether `what` is a wait the hub wrote for a stage that waits for the person.
pub(crate) fn is_stage_wait(what: &str) -> bool {
    what.starts_with(ROUND_WAIT) || what == SUMMARY_WAIT
}

/// The person's yes and a resume.
fn ends_a_hold(e: &Event) -> bool {
    matches!(
        &e.body,
        crate::event::Body::Known(Known::GoalResumed(_) | Known::GoalUnderstood(_))
    )
}

const NOT_HERE: &str = "the goal is at another stage";
const NOT_YOU: &str = "that is not yours to say";
const OLD: &str = "that was asked before; look again";

/// The moves from one stage to another.
fn step(at: Option<&Step>, e: CourseEvent, m: Move) -> Result<Step, &'static str> {
    use CourseEvent as E;
    let Move {
        by,
        actor,
        id,
        at: now,
    } = m;
    Ok(match (at, e) {
        (
            at,
            E::Workflow {
                mode: WorkflowMode::Interview,
                hub,
                ..
            },
        ) => match at {
            None if hub || by.person => Step::Placed,
            None => return Err(NOT_YOU),
            Some(s) if s.passed().is_none() => return Err(NOT_HERE),
            Some(_) if by.person => Step::Interview { round: None },
            Some(_) => return Err(NOT_YOU),
        },
        (
            Some(Step::Placed | Step::Interview { .. } | Step::Summary { .. }),
            E::Workflow {
                mode: WorkflowMode::None,
                quoted,
                ..
            },
        ) => {
            if !(by.person || by.root && quoted) {
                return Err(NOT_YOU);
            }
            Step::Work { since: now }
        }
        (Some(Step::Placed | Step::Interview { round: None }), E::Ask(d)) => {
            if !by.lead {
                return Err(NOT_YOU);
            }
            if let Some(why) = bad_round(d) {
                return Err(why);
            }
            Step::Interview {
                round: Some(Box::new(Round {
                    id: id.to_string(),
                    number: d.round,
                    questions: d.questions.clone(),
                    answers: Vec::new(),
                })),
            }
        }
        (Some(Step::Interview { round: Some(r) }), E::Answer { re, d }) => {
            if re != r.id || d.not_yet.is_some() {
                return Err(OLD);
            }
            // The lead writes down only what was said in its pane.
            if !(by.person || by.lead && d.via == "pane") {
                return Err(NOT_YOU);
            }
            Step::Interview {
                round: answered(r, d, actor, now)?,
            }
        }
        (Some(Step::Summary { id: summary, .. }), E::Answer { re, d }) => {
            let said = d.not_yet.as_deref().is_some_and(|w| !w.trim().is_empty());
            if re != summary {
                return Err(OLD);
            }
            if !by.person {
                return Err(NOT_YOU);
            }
            if !said || !d.answers.is_empty() || d.rest_as_recommended {
                return Err("say what is not right yet, and nothing else");
            }
            Step::Interview { round: None }
        }
        (Some(Step::Placed | Step::Interview { round: None }), E::SumUp(d)) => {
            if !by.lead {
                return Err(NOT_YOU);
            }
            if d.parts().iter().any(|(_, text)| text.trim().is_empty()) {
                return Err("a summary has five parts");
            }
            Step::Summary {
                id: id.to_string(),
                means: d.means.clone(),
                reached_when: d.reached_when.clone(),
                form: d.form.clone(),
                not_wanted: d.not_wanted.clone(),
                risks: d.risks.clone(),
            }
        }
        (Some(Step::Summary { id: summary, .. }), E::Yes { re }) => {
            if re != summary {
                return Err(OLD);
            }
            if !by.person {
                return Err(NOT_YOU);
            }
            Step::Understood {
                yes: id.to_string(),
            }
        }
        (Some(at), E::Stage { to, why }) => {
            let Some(passed) = at.passed() else {
                return Err(NOT_HERE);
            };
            if !by.lead {
                return Err(NOT_YOU);
            }
            if passed == Some(to) {
                return Err(NOT_HERE);
            }
            if passed.is_some_and(|p| to < p) && !why.is_some_and(|w| !w.trim().is_empty()) {
                return Err("a step back says why");
            }
            match to {
                Stage::Design => Step::Design { since: now },
                Stage::Architecture => Step::Architecture { since: now },
                Stage::Breakdown => Step::Breakdown { since: now },
                Stage::Work => Step::Work { since: now },
            }
        }
        _ => return Err(NOT_HERE),
    })
}

impl Course {
    pub(crate) fn is_none(&self) -> bool {
        *self == Self::None
    }

    /// Whether nothing new may start: before the person's yes, and while paused.
    pub fn locks(&self) -> bool {
        match self {
            Self::None => false,
            Self::Active { at } => at.passed().is_none(),
            Self::Paused { .. } => true,
        }
    }

    /// Whether the person has still to say yes to what the goal means, paused or not.
    pub(crate) fn before_yes(&self) -> bool {
        match self {
            Self::None => false,
            Self::Active { at } | Self::Paused { at, .. } => at.passed().is_none(),
        }
    }

    /// The transition table. `Err`: refused, and why. Every move needs an open goal: that is the
    /// caller's to check.
    pub fn next(&self, e: CourseEvent, m: Move) -> Result<Course, &'static str> {
        use CourseEvent as E;
        Ok(match (self, e) {
            (Self::Active { at }, E::Pause { why, ends, until }) => {
                if !(m.by.person || m.by.root || m.by.lead) {
                    return Err(NOT_YOU);
                }
                Self::Paused {
                    at: at.clone(),
                    by: m.actor.to_string(),
                    by_lead: m.by.lead && !m.by.root,
                    why: why.to_string(),
                    ends: ends.to_string(),
                    until,
                    since: Some(m.at),
                }
            }
            (
                Self::Paused {
                    at, by, by_lead, ..
                },
                E::Resume,
            ) => {
                if !(m.by.person || m.actor == by || *by_lead && m.by.lead) {
                    return Err(NOT_YOU);
                }
                Self::Active { at: at.clone() }
            }
            (Self::None, e) => Self::Active {
                at: step(None, e, m)?,
            },
            (Self::Active { at }, e) => Self::Active {
                at: step(Some(at), e, m)?,
            },
            (Self::Paused { .. }, _) => return Err("the goal is paused; resume it first"),
        })
    }

    /// An agent moved to another name: what it paused and answered is the new name's.
    pub(super) fn renamed(&mut self, swap: &dyn Fn(&mut String)) {
        let at = match self {
            Self::None => return,
            Self::Active { at } => at,
            Self::Paused { at, by, .. } => {
                swap(by);
                at
            }
        };
        if let Step::Interview { round: Some(round) } = at {
            round.answers.iter_mut().for_each(|g| swap(&mut g.by));
        }
    }

    /// The goal ended: a pause and what waited for somebody are gone. A reopening finds the
    /// stage.
    pub(super) fn end(&mut self) {
        if let Self::Paused { at, .. } = self {
            *self = Self::Active { at: at.clone() };
        }
        if let Self::Active { at } = self {
            at.end();
        }
    }
}

impl Goal {
    /// Its stage (#3035).
    #[allow(dead_code)] // for the board and the commands that write it
    pub fn course(&self) -> &Course {
        &self.course
    }
}

impl State {
    /// The goal an event of the stages moves and where to. `None`: not such an event.
    /// `goal.no_questions` moves no goal and is not asked here.
    fn course_step(&self, e: &Event, k: &Known) -> Option<Result<(String, Course), &'static str>> {
        let re = e.re.as_deref().unwrap_or_default();
        let (goal, event) = match k {
            Known::GoalWorkflow(d) => (
                &d.goal,
                CourseEvent::Workflow {
                    mode: d.mode,
                    quoted: d.words.as_deref().is_some_and(|w| !w.trim().is_empty()),
                    hub: e.actor.kind == ActorKind::Hub,
                },
            ),
            Known::GoalRoundAsked(d) => (&d.goal, CourseEvent::Ask(d)),
            Known::GoalRoundAnswered(d) => (&d.goal, CourseEvent::Answer { re, d }),
            Known::GoalSummedUp(d) => (&d.goal, CourseEvent::SumUp(d)),
            Known::GoalUnderstood(d) => (&d.goal, CourseEvent::Yes { re }),
            Known::GoalStage(d) => (
                &d.goal,
                CourseEvent::Stage {
                    to: d.stage,
                    why: d.why.as_deref(),
                },
            ),
            Known::GoalPaused(d) => (
                &d.goal,
                CourseEvent::Pause {
                    why: &d.why,
                    ends: &d.ends,
                    until: d.until,
                },
            ),
            Known::GoalResumed(d) => (&d.goal, CourseEvent::Resume),
            _ => return None,
        };
        let Some(g) = self.goals.get(goal) else {
            return Some(Err("there is no such goal"));
        };
        if !matches!(g.phase, GoalPhase::Open) {
            return Some(Err("the goal is not open"));
        }
        let m = Move {
            by: self.goal_by(&e.actor, Some(g)),
            actor: &e.actor.id,
            id: &e.id,
            at: e.ts,
        };
        Some(g.course.next(event, m).map(|next| (goal.clone(), next)))
    }

    pub(super) fn fold_course(&mut self, e: &Event, k: &Known) {
        if let Known::GoalNoQuestions(d) = k {
            if self.goal_by(&e.actor, None).person {
                self.no_questions.insert(d.start.clone());
                while self.no_questions.len() > MAX_NO_QUESTIONS {
                    self.no_questions.pop_first();
                }
            }
            return;
        }
        if let Some(Ok((goal, next))) = self.course_step(e, k)
            && let Some(g) = self.goals.get_mut(&goal)
        {
            if matches!(k, Known::GoalResumed(_)) {
                g.resumed = Some(e.ts);
            }
            // The hub's own, as the goal begins, is no press of theirs.
            if matches!(k, Known::GoalWorkflow(d) if d.mode == WorkflowMode::Interview)
                && e.actor.kind == ActorKind::Human
            {
                g.asked_first = Some(e.ts);
            }
            g.course = next;
            g.moved = e.ts;
            // The yes ends the summary's wait by itself too: a hub with the switch off writes no
            // end of it, and the switch on again would find the wait standing.
            if matches!(k, Known::GoalUnderstood(_)) {
                g.waits.retain(|_, w| !is_stage_wait(&w.what));
            }
        }
    }

    /// What the hub asks before it logs an event of the stages. `None`: not such an event.
    pub(crate) fn refuses_course(&self, e: &Event) -> Option<Result<(), String>> {
        let crate::event::Body::Known(k) = &e.body else {
            return None;
        };
        if matches!(k, Known::GoalNoQuestions(_)) {
            return Some(Ok(()));
        }
        let goal = k.goal().unwrap_or_default().to_string();
        let step = self.course_step(e, k)?;
        Some(step.map(|_| ()).map_err(|why| format!("{goal}: {why}")))
    }

    /// The stages of `g` as every reader but the table takes them: none with the switch off
    /// ([`State::stages_off`]), and as they were again with it on.
    pub(crate) fn course_of<'a>(&self, g: &'a Goal) -> &'a Course {
        const NONE: &Course = &Course::None;
        if self.stages_off { NONE } else { &g.course }
    }

    /// Why nothing new may start on `goal`, if nothing may (#3035).
    pub(crate) fn goal_locked(&self, goal: &str) -> Option<String> {
        let g = self.goals.get(goal)?;
        let course = self.course_of(g);
        if g.phase.ended() || !course.locks() {
            return None;
        }
        Some(match course {
            Course::Paused { by, why, .. } => {
                format!("{goal} is paused by {by}: {why}. Nothing new starts until it is resumed.")
            }
            Course::Active { at } => format!(
                "{goal}: the person has not confirmed what it means yet (stage: {}). Nothing \
                 starts before that. The person can skip it on the goal's page.",
                at.called()
            ),
            Course::None => return None,
        })
    }

    /// Since when the 2 hours of a queued spawn count: from when it was queued, or a later end
    /// of a pause. `None`: a pause holds it, so none count: it waits and starts afterwards.
    /// A pause holds it where its goal is paused (the one `args` name, else the one `by` would
    /// hand on: of its open tasks, else the one it leads), and where `by` may start nothing and
    /// leads a paused goal. A pause of a lead's other goal holds nothing.
    pub(crate) fn queue_clock(
        &self,
        by: &str,
        args: &[String],
        since: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let named = (args.iter())
            .find_map(|a| a.strip_prefix("--goal="))
            .or_else(|| {
                args.windows(2)
                    .find(|w| w[0] == "--goal")
                    .map(|w| w[1].as_str())
            })
            .map(|g| format!("goal:{}", g.trim_start_matches("goal:")));
        let led = |id: &str| {
            let g = self.goals.get(id);
            g.is_some_and(|g| g.answers.lead() == Some(by))
        };
        let its: Vec<&str> = match &named {
            Some(named) => vec![named],
            None => {
                let mut own: Vec<&str> = (self.open_tasks_of(by)).filter_map(|(_, g)| g).collect();
                own.sort_unstable();
                own.dedup();
                if own.is_empty() {
                    own = (self.goals.keys().map(String::as_str))
                        .filter(|g| led(g))
                        .collect();
                }
                match own.len() {
                    1 if !args.iter().any(|a| a == "--no-goal") => own,
                    _ => Vec::new(),
                }
            }
        };
        let shut = named.is_none() && self.refuses_start_by(by).is_some();
        let mut clock = since;
        for (id, g) in &self.goals {
            let holds = its.contains(&id.as_str()) || (named.is_none() && led(id));
            if !holds || g.phase.ended() {
                continue;
            }
            let paused = matches!(self.course_of(g), Course::Paused { .. });
            if paused && (its.contains(&id.as_str()) || shut) {
                return None;
            }
            clock = clock.max(g.resumed.unwrap_or(since));
        }
        Some(clock)
    }

    /// The open tasks `agent` holds: each with its goal, if it has one.
    fn open_tasks_of<'a>(
        &'a self,
        agent: &'a str,
    ) -> impl Iterator<Item = (&'a str, Option<&'a str>)> {
        (self.tasks.iter())
            .filter(move |(_, t)| t.owner() == Some(agent) && !t.state().is_terminal())
            .map(|(id, t)| (id.as_str(), t.goal.as_ref().map(|g| g.goal.as_str())))
    }

    /// Why `agent` may not take `task` on `goal`: the goal is locked and this is not the one
    /// task of its lead. Where no lead is named yet, the agent about to be it (`leads`) may.
    /// `None` for `agent`: nobody would hold it.
    pub(crate) fn refuses_holding(
        &self,
        goal: &str,
        task: &str,
        agent: Option<&str>,
        leads: bool,
    ) -> Option<String> {
        let why = self.goal_locked(goal)?;
        let lead = self.goals.get(goal).and_then(|g| g.answers.lead());
        let own = agent.is_some_and(|agent| {
            lead.map_or(leads, |lead| lead == agent)
                && !(self.open_tasks_of(agent)).any(|(t, g)| g == Some(goal) && t != task)
        });
        (!own).then_some(why)
    }

    pub(crate) fn is_lead_role(&self, agent: &str) -> bool {
        (self.roles.get(agent)).is_some_and(|r| is_lead_level(r.level))
    }

    /// A goal's stages (#3035) at the hub's door: their events, by the release's switch
    /// ([`State::stages_off`]) and the table, and what a stage that is not passed yet refuses.
    pub(crate) fn refuses_stages(&self, e: &Event) -> Option<String> {
        match self.refuses_course(e) {
            // With the switch off only what ends a hold is written, by the table as ever: an
            // older program reads both.
            Some(_) if self.stages_off && !ends_a_hold(e) => {
                Some("this release does not write a goal's stages yet".into())
            }
            Some(why) => why.err(),
            None => self.refuses_locked(e),
        }
    }

    /// The stages' waits of every open goal brought in line with its stage, by the rule
    /// [`State::stage_follows`] uses: what a hub writes at its start. A build with the switch off
    /// wrote none, so a resume or a proposed close taken then left a wait missing or standing.
    pub(crate) fn stage_waits_due(&self, now: DateTime<Utc>) -> Vec<Event> {
        let mut out = Vec::new();
        for (goal, g) in self.goals.iter().filter(|(_, g)| !g.phase.ended()) {
            out.extend(stage_waits(goal, g, &|actor, body| {
                let mut f = Envelope::new(actor.clone(), g.project.clone(), body);
                f.ts = now;
                f
            }));
        }
        out
    }

    /// What the hub writes of its own after `e`, which it is about to log: a new open goal
    /// begins with its interview, and a round that waits for answers is a wait on the person,
    /// which every older page and terminal shows.
    pub(crate) fn stage_follows(&self, e: &Event) -> Vec<Event> {
        let Some((k, goal)) = followed(e) else {
            return Vec::new();
        };
        let mut after = self.clone();
        after.apply(e);
        let Some(g) = after.goals.get(goal) else {
            return Vec::new();
        };
        let write = |actor: &Actor, body: Known| {
            let mut f = Envelope::new(actor.clone(), e.project.clone(), body);
            f.ts = e.ts;
            f
        };
        let mut out = Vec::new();
        // Only a goal that `e` itself opens: the person's accept of new words for a goal that
        // works, or a second `goal.created` of its id, starts no interview.
        let new = matches!(k, Known::GoalCreated(_) | Known::GoalAccepted(_))
            && (self.goals.get(goal)).is_none_or(|g| g.phase == GoalPhase::Proposed);
        let asked_not = g
            .start
            .as_ref()
            .is_some_and(|s| after.no_questions.contains(s));
        if new && g.phase == GoalPhase::Open && g.course.is_none() && !asked_not {
            let body = Known::GoalWorkflow(crate::event::GoalWorkflow {
                goal: goal.clone(),
                mode: WorkflowMode::Interview,
                words: None,
            });
            out.push(write(&hub(), body).into_event());
        }
        out.extend(stage_waits(goal, g, &write));
        out
    }

    /// The doors a locked goal shuts. A host's and the hub's own events pass: they follow what
    /// was allowed before.
    pub(crate) fn refuses_locked(&self, e: &Event) -> Option<String> {
        let crate::event::Body::Known(k) = &e.body else {
            return None;
        };
        if matches!(e.actor.kind, ActorKind::Host | ActorKind::Hub) {
            return None;
        }
        let task = e.task.as_deref().unwrap_or_default();
        match k {
            Known::TaskGoalSet(d) => {
                let goal = d.goal.as_deref()?;
                let t = self.tasks.get(task);
                if t.is_some_and(|t| t.goal.as_ref().is_some_and(|g| g.goal == goal)) {
                    return None;
                }
                let owner = self.owner_of(task);
                let leads = owner.is_some_and(|o| self.is_lead_role(o));
                self.refuses_holding(goal, task, owner, leads)
            }
            Known::TaskAssigned(d) => {
                let goal = &self.tasks.get(task)?.goal.as_ref()?.goal;
                let why = self.goal_locked(goal)?;
                let lead = self.goals.get(goal)?.answers.lead();
                let may = lead.map_or_else(|| self.is_lead_role(&d.agent), |l| l == d.agent);
                (!may).then_some(why)
            }
            // A lead with nothing but a locked goal starts nobody, on that goal or beside it.
            // Its own handoff passes.
            Known::SpawnRequested(r) if r.replaces.is_none() => self.refuses_start_by(&e.actor.id),
            _ => None,
        }
    }

    /// Why `agent`, a lead with nothing but a locked goal, starts nobody.
    pub(crate) fn refuses_start_by(&self, agent: &str) -> Option<String> {
        let led = |goal: &str| {
            let g = self.goals.get(goal);
            g.is_some_and(|g| g.answers.lead() == Some(agent))
        };
        let why = (self.goals.keys())
            .filter(|g| led(g))
            .find_map(|g| self.goal_locked(g))?;
        let elsewhere = (self.open_tasks_of(agent))
            .any(|(_, g)| !g.is_some_and(|g| led(g) && self.goal_locked(g).is_some()));
        (!elsewhere).then_some(why)
    }

    /// Whether `agent` leads a goal that has stages, locked now or not. Its `spawn.requested`
    /// is then sent or refused at once, never spooled: a refused line of the spool makes a host
    /// fold its whole log again.
    pub(crate) fn leads_staged_goal(&self, agent: &str) -> bool {
        (self.goals.values())
            .any(|g| !self.course_of(g).is_none() && g.answers.lead() == Some(agent))
    }
}
