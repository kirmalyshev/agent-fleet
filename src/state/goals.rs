//! Goals (#2130): what should be true in the end, and which lead answers for it.
//!
//! Three tables, each one value with its own `next`: the phase (`GoalPhase`), who answers
//! (`Answers`) and a change somebody asked for (`Asked`). The state holds the current version of
//! the words alone; the older ones are in the log. Who may change the words is `words_rule`, and
//! the events of other contexts come in through `State::goals_hear`.

use super::*;
use crate::event::{
    Actor, BOARD_ACTOR, GoalChangeAccepted, GoalChangeProposed, GoalChanged, GoalClosed,
    GoalCreated, GoalOutcome, LinkRole, LookOutcome, PrPhase, PrState, TaskLooked, is_goal_id,
    over_goal_limit,
};

mod course;
mod marks;
mod order;
#[allow(unused_imports)] // for the commands and the board (#3035)
pub(crate) use course::is_stage_wait;
pub use course::{Course, Step, stage_followed};
#[allow(unused_imports)] // for the commands and the board (#2130)
pub use marks::*;
pub use order::Place;

/// A goal. Once ended it keeps only what reopening it and the list of goals need: its project,
/// words, phase and dates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Goal {
    pub project: String,
    // Ended goals keep their words: 1000 of them add 839 KB to a 3.4 MB snapshot, at 280
    // characters a text (measured, #2150). The way out: read the words of old ones from the log.
    pub words: GoalWords,
    pub made: DateTime<Utc>,
    /// When it last moved: work on it, a question, or its own start and reopening.
    pub moved: DateTime<Utc>,
    phase: GoalPhase,
    #[serde(default, skip_serializing_if = "Answers::is_nobody")]
    answers: Answers,
    #[serde(default, skip_serializing_if = "Asked::is_none")]
    asked: Asked,
    /// Its stage (#3035). `None`: the goal works with none.
    #[serde(default, skip_serializing_if = "Course::is_none")]
    course: Course,
    /// When its last pause ended: a queued spawn's time to wait counts from there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resumed: Option<DateTime<Utc>>,
    /// The lead's own sentences on where it stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<Said>,
    /// The open waits, by the id of their `goal.wait_added`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub waits: BTreeMap<String, GoalWait>,
    /// One for each version of the words, the first first. The words of the old ones stay in the
    /// log, under the event each names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<Version>,
    /// The Start new text it was written from (the `re` of its `goal.created`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// Who ended it, and on which words (#3306). `None` while it runs, and for one that ended
    /// before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<EndedBy>,
    /// When the person last reopened it: words from before end it no more (#3306).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopened: Option<DateTime<Utc>>,
    /// When the person last pressed "Ask me first": words from before skip no questions (#3306).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_first: Option<DateTime<Utc>>,
    /// When the person last said no to new words, by a press or in words the coordinator
    /// quoted: a line from before dictates none (#3306).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_refused: Option<DateTime<Utc>>,
    /// `goal.linked` (#2823), the first added first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    /// The placed ones of its open tasks, the first first (#2576).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<Place>,
}

/// Who ended a goal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EndedBy {
    pub by: String,
    /// The person's words the coordinator quoted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

/// How many links one goal or task keeps.
pub const MAX_LINKS: usize = 20;

/// One link of a goal or a task (#2823).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Link {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "LinkRole::is_related")]
    pub role: LinkRole,
}

/// Only a web address: the board shows it as a link.
pub(crate) fn web_address(url: &str) -> bool {
    ["http://", "https://"]
        .iter()
        .any(|s| url.strip_prefix(s).is_some_and(|rest| !rest.is_empty()))
}

/// Adds `url`, takes its new title and role, or with `removed` takes it away. One past `MAX_LINKS` is
/// not taken.
pub(super) fn set_link(
    links: &mut Vec<Link>,
    url: &str,
    title: Option<&str>,
    role: LinkRole,
    removed: bool,
) {
    if removed {
        links.retain(|l| l.url != url);
        return;
    }
    if !web_address(url) {
        return;
    }
    let title = title.map(str::to_string);
    if let Some(l) = links.iter_mut().find(|l| l.url == url) {
        l.title = title.or(l.title.take());
        l.role = role;
    } else if links.len() < MAX_LINKS {
        let url = url.to_string();
        links.push(Link { url, title, role });
    }
}

/// What a version of a goal's words keeps once a newer one stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Version {
    /// The event that holds its words: `goal.created`, `goal.changed` or `goal.change_proposed`.
    pub from: String,
    pub by: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The person said yes to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepted: bool,
    /// When the person said yes to it by `goal.accepted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<DateTime<Utc>>,
    /// The project lead's `goal.checked` of this version (#2823). A new version has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<Checked>,
}

/// The current version of a goal's words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GoalWords {
    /// The fold counts: 1 at the start.
    pub version: u32,
    pub text: String,
    /// How we will know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    pub by: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// They are the person's: written, given at Start new, or accepted by them. Nothing makes
    /// them the lead's again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persons: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Said {
    pub text: String,
    pub by: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GoalWait {
    pub what: String,
    /// `operator`, or a name in words.
    pub on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    pub since: DateTime<Utc>,
}

/// What a task's `task.goal` and `task.looked` left on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskGoal {
    pub goal: String,
    /// The version of the day it was put under the goal: it counts as looked at for that one.
    pub since: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub looked: Option<Looked>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Looked {
    pub version: u32,
    pub by: String,
}

/// How an actor stands to one goal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct By {
    /// The operator, on the board.
    pub person: bool,
    pub root: bool,
    /// It answers for this goal.
    pub lead: bool,
    /// It holds a lead's role.
    pub any_lead: bool,
}

/// What an actor may do with the words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MayChange {
    AtOnce,
    /// Proposes, and the person decides.
    Asks,
    No,
}

/// The one rule of who may change the words. The coordinator asks the lead for the lead's own
/// words in a tell, so there is no event for that.
pub fn words_rule(persons: bool, by: By) -> MayChange {
    if by.person {
        MayChange::AtOnce
    } else if persons && (by.lead || by.root) {
        MayChange::Asks
    } else if !persons && by.lead {
        MayChange::AtOnce
    } else {
        MayChange::No
    }
}

/// A lead's proposal to close, as the goal holds it while it waits for the person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Closing {
    /// The `goal.close_proposed`.
    pub id: String,
    pub version: u32,
    pub by: String,
    pub at: DateTime<Utc>,
    pub reached: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Checked {
    pub by: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

/// Table 1. `Reached` and `Dropped` are left only by a reopening that names their close.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GoalPhase {
    /// Written by the coordinator for work that was already open.
    Proposed,
    Open,
    Closing(Closing),
    Reached {
        /// The `goal.closed`.
        closed: String,
        at: DateTime<Utc>,
    },
    Dropped {
        closed: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum PhaseEvent<'a> {
    /// `goal.accepted`.
    Accept,
    /// A new version of the words; who may write one is `words_rule`'s.
    NewWords,
    /// `goal.given` to another lead.
    Given,
    /// `goal.close_proposed`, by a lead that has confirmed the current version.
    Propose(Closing),
    Return {
        re: &'a str,
        actor: &'a str,
    },
    /// `goal.checked`, by the project lead: that it is one is the caller's to check.
    Check,
    Close {
        re: Option<&'a str>,
        outcome: GoalOutcome,
        id: &'a str,
        at: DateTime<Utc>,
        /// It carries words of the person's: that they are theirs, the hub checked.
        quoted: bool,
    },
    Reopen {
        re: &'a str,
    },
}

impl GoalPhase {
    pub fn ended(&self) -> bool {
        matches!(self, Self::Reached { .. } | Self::Dropped { .. })
    }

    /// The transition table. `None`: refused. A move that may happen and leaves the phase as it
    /// is returns it.
    pub fn next(&self, e: &PhaseEvent, by: By) -> Option<GoalPhase> {
        use PhaseEvent as E;
        let ends = |outcome: GoalOutcome, id: &str, at| {
            let closed = id.to_string();
            match outcome {
                GoalOutcome::Reached => Self::Reached { closed, at },
                GoalOutcome::Dropped => Self::Dropped { closed, at },
            }
        };
        Some(match (self, e) {
            (Self::Proposed, E::Accept) if by.person => Self::Open,
            (Self::Open | Self::Closing(_), E::Accept) if by.person => self.clone(),
            (Self::Proposed | Self::Open, E::NewWords) => self.clone(),
            // The proposal to close was about the old words.
            (Self::Closing(_), E::NewWords) => Self::Open,
            (Self::Proposed | Self::Open, E::Given) if by.person || by.root => self.clone(),
            // The new lead has not said it.
            (Self::Closing(_), E::Given) if by.person || by.root => Self::Open,
            (Self::Open, E::Propose(c)) if by.lead => Self::Closing(c.clone()),
            (Self::Closing(c), E::Return { re, actor })
                if *re == c.id && (by.person || *actor == c.by) =>
            {
                Self::Open
            }
            (Self::Proposed, E::Check) => Self::Proposed,
            (
                Self::Closing(c),
                E::Close {
                    re: Some(re),
                    outcome,
                    id,
                    at,
                    ..
                },
            ) if *re == c.id && by.person => ends(*outcome, id, *at),
            (
                Self::Open | Self::Closing(_),
                E::Close {
                    re: None,
                    outcome,
                    id,
                    at,
                    ..
                },
            ) if by.person => ends(*outcome, id, *at),
            (
                Self::Proposed,
                E::Close {
                    re: None,
                    outcome: GoalOutcome::Dropped,
                    id,
                    at,
                    ..
                },
            ) if by.person || by.root => ends(GoalOutcome::Dropped, id, *at),
            // The coordinator, on the person's words (#3306).
            (
                Self::Open,
                E::Close {
                    re: None,
                    outcome,
                    id,
                    at,
                    quoted: true,
                },
            ) if by.root => ends(*outcome, id, *at),
            (
                Self::Closing(c),
                E::Close {
                    re,
                    outcome,
                    id,
                    at,
                    quoted: true,
                },
            ) if by.root && re.is_none_or(|r| r == c.id) => ends(*outcome, id, *at),
            (Self::Reached { closed, .. } | Self::Dropped { closed, .. }, E::Reopen { re })
                if re == closed && by.person =>
            {
                Self::Open
            }
            _ => return None,
        })
    }
}

/// Table 2: who answers, and what this lead has confirmed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Answers {
    #[default]
    Nobody,
    Unconfirmed {
        lead: String,
    },
    Confirmed {
        lead: String,
        version: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnswersEvent<'a> {
    Given {
        lead: &'a str,
    },
    /// `goal.confirmed` of `version` by `actor`, while `current` is the newest.
    Confirm {
        actor: &'a str,
        version: u32,
        current: u32,
    },
    /// `actor` wrote `version` of its own words, at once: it has read what it wrote.
    Wrote {
        actor: &'a str,
        version: u32,
    },
    /// A new session under `agent`: it has read nothing yet.
    NewSession {
        agent: &'a str,
    },
    Ended,
}

impl Answers {
    fn is_nobody(&self) -> bool {
        *self == Self::Nobody
    }

    pub fn lead(&self) -> Option<&str> {
        match self {
            Self::Nobody => None,
            Self::Unconfirmed { lead } | Self::Confirmed { lead, .. } => Some(lead),
        }
    }

    /// The transition table. `None`: refused, or nothing to change. Who may give a goal is the
    /// phase table's.
    pub fn next(&self, e: AnswersEvent) -> Option<Answers> {
        use AnswersEvent as E;
        Some(match (self, e) {
            (_, E::Given { lead }) if self.lead() != Some(lead) => {
                Self::Unconfirmed { lead: lead.into() }
            }
            (
                Self::Unconfirmed { lead } | Self::Confirmed { lead, .. },
                E::Confirm {
                    actor,
                    version,
                    current,
                },
            ) if actor == lead && version == current => Self::Confirmed {
                lead: lead.clone(),
                version,
            },
            (
                Self::Unconfirmed { lead } | Self::Confirmed { lead, .. },
                E::Wrote { actor, version },
            ) if actor == lead => Self::Confirmed {
                lead: lead.clone(),
                version,
            },
            (Self::Confirmed { lead, .. }, E::NewSession { agent }) if agent == lead => {
                Self::Unconfirmed { lead: lead.clone() }
            }
            (Self::Unconfirmed { .. } | Self::Confirmed { .. }, E::Ended) => Self::Nobody,
            _ => return None,
        })
    }
}

/// A change of the person's words that waits for their yes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Proposal {
    /// The `goal.change_proposed`.
    pub id: String,
    /// The version it stands on.
    pub on: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    pub why: String,
    pub by: String,
}

/// Table 3: a change somebody asked for. A goal has at most one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Asked {
    #[default]
    None,
    Waiting(Proposal),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AskedEvent<'a> {
    /// Who may ask, on which version and in which phase is checked before it gets here.
    Propose(Proposal),
    Accept {
        re: &'a str,
        actor: &'a str,
        /// The event carries the person's words (#3306).
        quoted: bool,
    },
    Refuse {
        re: &'a str,
        actor: &'a str,
    },
    /// New words, another lead or the goal's end: what was asked is about something else now.
    Fall,
}

impl Asked {
    fn is_none(&self) -> bool {
        *self == Self::None
    }

    /// The transition table. `None`: refused.
    pub fn next(&self, e: &AskedEvent, by: By) -> Option<Asked> {
        use AskedEvent as E;
        Some(match (self, e) {
            (Self::None, E::Propose(p)) => Self::Waiting(p.clone()),
            (Self::Waiting(p), E::Accept { re, .. }) if *re == p.id && by.person => Self::None,
            // The coordinator's own, on the person's words (#3306).
            (
                Self::Waiting(p),
                E::Accept {
                    re,
                    actor,
                    quoted: true,
                },
            ) if *re == p.id && by.root && *actor == p.by => Self::None,
            (Self::Waiting(p), E::Refuse { re, actor })
                if *re == p.id && (by.person || *actor == p.by) =>
            {
                Self::None
            }
            (Self::Waiting(_), E::Fall) => Self::None,
            _ => return None,
        })
    }
}

/// The words after a change of `now`: a missing `text` or `known` stays, an empty `known` takes
/// it away. `None`: an empty text, or the same words as now.
fn new_words(
    now: &GoalWords,
    text: Option<&str>,
    known: Option<&str>,
) -> Option<(String, Option<String>)> {
    let text = match text {
        Some(t) if t.trim().is_empty() => return None,
        Some(t) => t.to_string(),
        None => now.text.clone(),
    };
    let known = match known {
        Some(k) => Some(k.to_string()).filter(|k| !k.trim().is_empty()),
        None => now.known.clone(),
    };
    (text != now.text || known != now.known).then_some((text, known))
}

/// `again` names an older version and the hub copied its words into the event.
fn again_stands(again: Option<u32>, text: Option<&str>, current: u32) -> bool {
    again.is_none_or(|n| n >= 1 && n < current && text.is_some())
}

impl Goal {
    /// What a give to the holder says: it changes nothing.
    pub fn has_already(&self, id: &str, lead: &str) -> String {
        let asks = match self.phase {
            GoalPhase::Closing(_) => {
                " and asks to close it; tell it what is missing, or the person presses Not yet"
            }
            _ => "",
        };
        format!("{lead} has {id} already{asks}")
    }

    // The three below are for the commands and the board (#2130).
    #[allow(dead_code)]
    pub fn phase(&self) -> &GoalPhase {
        &self.phase
    }

    #[allow(dead_code)]
    pub fn answers(&self) -> &Answers {
        &self.answers
    }

    #[allow(dead_code)]
    pub fn asked(&self) -> &Asked {
        &self.asked
    }

    fn set_words(&mut self, from: &str, text: String, known: Option<String>, words: GoalWords) {
        self.versions.push(Version {
            from: from.into(),
            by: words.by.clone(),
            at: words.at,
            why: words.why.clone(),
            accepted: false,
            accepted_at: None,
            checked: None,
        });
        self.words = GoalWords {
            version: self.words.version + 1,
            text,
            known,
            ..words
        };
    }

    /// The proposal that waits falls.
    fn fall(&mut self) {
        if let Some(next) = self.asked.next(&AskedEvent::Fall, By::default()) {
            self.asked = next;
        }
    }

    /// Drops what an ended goal does not need.
    fn end(&mut self) {
        if let Some(next) = self.answers.next(AnswersEvent::Ended) {
            self.answers = next;
        }
        self.fall();
        self.course.end();
        self.said = None;
        self.waits.clear();
        self.words.why = None;
    }

    fn change(&mut self, e: &Event, d: &GoalChanged, by: By) {
        let now = &self.words;
        if d.on != now.version
            || words_rule(now.persons, by) != MayChange::AtOnce
            || !again_stands(d.again, d.text.as_deref(), now.version)
        {
            return;
        }
        let Some((text, known)) = new_words(now, d.text.as_deref(), d.known.as_deref()) else {
            return;
        };
        let Some(phase) = self.phase.next(&PhaseEvent::NewWords, by) else {
            return;
        };
        let words = GoalWords {
            by: e.actor.id.clone(),
            at: e.ts,
            why: d.why.clone(),
            persons: now.persons || by.person,
            ..now.clone()
        };
        let own = !self.words.persons && by.lead;
        self.set_words(&e.id, text, known, words);
        self.phase = phase;
        self.fall();
        let wrote = AnswersEvent::Wrote {
            actor: &e.actor.id,
            version: self.words.version,
        };
        if let Some(next) = self.answers.next(wrote).filter(|_| own) {
            self.answers = next;
        }
    }

    fn propose(&mut self, e: &Event, d: &GoalChangeProposed, by: By) {
        let now = &self.words;
        // A goal that is Closing takes no proposal: the person sees one question at a time.
        if self.phase != GoalPhase::Open
            || d.on != now.version
            || words_rule(now.persons, by) != MayChange::Asks
            || !again_stands(d.again, d.text.as_deref(), now.version)
        {
            return;
        }
        let Some((text, known)) = new_words(now, d.text.as_deref(), d.known.as_deref()) else {
            return;
        };
        let proposal = Proposal {
            id: e.id.clone(),
            on: d.on,
            text,
            known,
            why: d.why.clone(),
            by: e.actor.id.clone(),
        };
        if let Some(next) = self.asked.next(&AskedEvent::Propose(proposal), by) {
            self.asked = next;
        }
    }

    fn accept_change(&mut self, e: &Event, d: &GoalChangeAccepted, re: &str, by: By) {
        let Asked::Waiting(p) = self.asked.clone() else {
            return;
        };
        let (Some(asked), Some(phase)) = (
            self.asked.next(
                &AskedEvent::Accept {
                    re,
                    actor: &e.actor.id,
                    quoted: d.said.as_deref().is_some_and(|w| !w.trim().is_empty()),
                },
                by,
            ),
            self.phase.next(&PhaseEvent::NewWords, by),
        ) else {
            return;
        };
        let words = GoalWords {
            by: p.by,
            at: e.ts,
            why: Some(p.why),
            persons: true,
            ..self.words.clone()
        };
        self.set_words(&p.id, p.text, p.known, words);
        if let Some(v) = self.versions.last_mut() {
            v.accepted = true;
        }
        self.asked = asked;
        self.phase = phase;
    }

    fn give(&mut self, lead: &str, by: By) {
        let (Some(answers), Some(phase)) = (
            self.answers.next(AnswersEvent::Given { lead }),
            self.phase.next(&PhaseEvent::Given, by),
        ) else {
            return;
        };
        self.answers = answers;
        self.phase = phase;
        self.fall();
    }

    fn propose_close(&mut self, closing: Closing, by: By) {
        let confirmed = Answers::Confirmed {
            lead: closing.by.clone(),
            version: self.words.version,
        };
        if closing.version != self.words.version
            || self.answers != confirmed
            || !self.asked.is_none()
        {
            return;
        }
        if let Some(next) = self.phase.next(&PhaseEvent::Propose(closing), by) {
            self.phase = next;
        }
    }

    fn close(&mut self, e: &Event, d: &GoalClosed, by: By) {
        let close = PhaseEvent::Close {
            re: e.re.as_deref(),
            outcome: d.outcome,
            id: &e.id,
            at: e.ts,
            quoted: d.why.as_deref().is_some_and(|w| !w.trim().is_empty()),
        };
        if let Some(next) = self.phase.next(&close, by) {
            self.phase = next;
            self.end();
            self.ended = Some(EndedBy {
                by: e.actor.id.clone(),
                words: d.why.clone(),
            });
        }
    }
}

/// What other contexts tell goals. Goals keeps no copy of who is up: it asks `State`.
pub(crate) enum Heard<'a> {
    /// A new session under this name (`agent.up` of a new life, or a successor taking it).
    NewSession(&'a str),
    /// An `agent.renamed` that moves names by hand (`rename` and `succeed` swap the whole state).
    Renamed { from: &'a str, to: &'a str },
    /// A `pr.state`, before it is folded.
    Pr(&'a PrState, DateTime<Utc>),
    /// An event that may be a move of a goal, after it is folded.
    Event(&'a Event, &'a Known),
}

impl State {
    /// The one way another context's event reaches goals.
    pub(crate) fn goals_hear(&mut self, heard: Heard) {
        match heard {
            // Most logs and most events have no goal to tell; a rename also moves `created_by`.
            Heard::Pr(..) | Heard::Event(..) if self.goals.is_empty() => {}
            Heard::NewSession(agent) => {
                for g in self.goals.values_mut() {
                    if let Some(next) = g.answers.next(AnswersEvent::NewSession { agent }) {
                        g.answers = next;
                    }
                }
            }
            Heard::Renamed { from, to } => self.goals_renamed(from, to),
            Heard::Pr(d, at) => self.goals_pr(d, at),
            Heard::Event(e, k) => {
                // Only what the fold took: a refused event moves nothing.
                let task = match k {
                    Known::TaskAssigned(_) => e.task.clone().filter(|id| {
                        (self.tasks.get(id)).is_some_and(|t| t.attempt() == Some(e.id.as_str()))
                    }),
                    Known::TaskState(_) => e.task.clone().filter(|id| {
                        (self.tasks.get(id)).is_some_and(|t| t.terminal() == Some(e.id.as_str()))
                    }),
                    Known::BlockerRaised(_) | Known::DepAdded(_) | Known::AskRaised(_) => {
                        e.task.clone()
                    }
                    Known::AskAnswered(_) => (e.re.as_ref())
                        .and_then(|re| self.asks.get(re))
                        .filter(|a| a.ask().task.is_some() && a.open().is_none())
                        .and_then(|a| a.ask().task.clone()),
                    _ => None,
                };
                if let Some(task) = task {
                    self.goal_moved(&task, e.ts);
                }
            }
        }
    }

    fn goal_moved(&mut self, task: &str, at: DateTime<Utc>) {
        let goal = self.tasks.get(task).and_then(|t| t.goal.as_ref());
        if let Some(g) = goal.and_then(|tg| self.goals.get_mut(&tg.goal))
            && !g.phase.ended()
        {
            g.moved = g.moved.max(at);
        }
    }

    fn goals_renamed(&mut self, from: &str, to: &str) {
        let swap = |id: &mut String| {
            if id == from {
                *id = to.to_string();
            }
        };
        for g in self.goals.values_mut() {
            swap(&mut g.words.by);
            match &mut g.answers {
                Answers::Nobody => {}
                Answers::Unconfirmed { lead } | Answers::Confirmed { lead, .. } => swap(lead),
            }
            if let Asked::Waiting(p) = &mut g.asked {
                swap(&mut p.by);
            }
            if let GoalPhase::Closing(c) = &mut g.phase {
                swap(&mut c.by);
            }
            if let Some(s) = &mut g.said {
                swap(&mut s.by);
            }
            g.course.renamed(&swap);
        }
        for t in self.tasks.values_mut() {
            if let Some(by) = &mut t.created_by {
                swap(by);
            }
            if let Some(looked) = t.goal.as_mut().and_then(|g| g.looked.as_mut()) {
                swap(&mut looked.by);
            }
        }
    }

    /// A PR opened, merged or closed moves the goals of the tasks its implementer, or the lead
    /// that wrote it, owns or last owned: a PR names no task. Finished ones too, as a task is often
    /// done before its merge.
    fn goals_pr(&mut self, d: &PrState, at: DateTime<Utc>) {
        let key = Self::verdict_key(&d.repo, d.pr);
        let was = self.pr_states.get(&key);
        let moved = was.is_none_or(|o| {
            let draft = |p| matches!(p, PrPhase::Open | PrPhase::Draft);
            o.at <= at
                && o.state.state != d.state
                && o.state.state.may_become(d.state)
                && !(draft(o.state.state) && draft(d.state))
        });
        let Some(open) = self.open_pr(&d.repo, d.pr).filter(|_| moved) else {
            return;
        };
        let authors: Vec<String> = match &open.implementer {
            Some(i) => vec![i.clone()],
            None => open.lead_authors.clone(),
        };
        let tasks: Vec<String> = self
            .tasks
            .iter()
            .filter(|(_, t)| {
                t.goal.is_some()
                    && (t.owner_or_last_owner()).is_some_and(|o| authors.iter().any(|a| a == o))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for task in tasks {
            self.goal_moved(&task, at);
        }
    }

    /// The coordinator `id`, for a move the hub tries before it logs it.
    pub(crate) fn goal_root(&self, id: &str) -> By {
        By {
            root: self.is_root(id),
            ..By::default()
        }
    }

    /// How `actor` stands to `goal` (none: a goal that is not made yet).
    pub(super) fn goal_by(&self, actor: &Actor, goal: Option<&Goal>) -> By {
        let agent = actor.kind == ActorKind::Agent;
        let id = actor.id.as_str();
        By {
            person: actor.kind == ActorKind::Human && id == BOARD_ACTOR,
            root: agent && self.is_root(id),
            lead: agent && goal.is_some_and(|g| g.answers.lead() == Some(id)),
            any_lead: agent && self.roles.get(id).is_some_and(|r| is_lead_level(r.level)),
        }
    }

    /// Who may say which goal a task hangs on: its owner, the agent that made it, the leads above
    /// either, the coordinator and the person.
    pub(crate) fn may_set_goal(&self, actor: &Actor, task: &Task) -> bool {
        let by = self.goal_by(actor, None);
        by.person
            || by.root
            || actor.kind == ActorKind::Agent
                && [task.owner(), task.created_by.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|who| who == actor.id || self.chain(who).contains(&actor.id.as_str()))
    }

    fn create_goal(&mut self, e: &Event, d: &GoalCreated) {
        // One name in the whole fleet: a second goal under it changes nothing.
        if !is_goal_id(&d.goal) || self.goals.contains_key(&d.goal) || d.text.trim().is_empty() {
            return;
        }
        let by = self.goal_by(&e.actor, None);
        let may = if d.proposed {
            by.root
        } else {
            by.person || by.root || by.any_lead
        };
        if !may {
            return;
        }
        let answers = if by.any_lead && !by.root && !d.proposed {
            Answers::Confirmed {
                lead: e.actor.id.clone(),
                version: 1,
            }
        } else {
            Answers::Nobody
        };
        self.goals.insert(
            d.goal.clone(),
            Goal {
                project: d.project.clone(),
                words: GoalWords {
                    version: 1,
                    text: d.text.clone(),
                    known: d.known.clone().filter(|k| !k.trim().is_empty()),
                    by: e.actor.id.clone(),
                    at: e.ts,
                    why: None,
                    // A text from Start new is the person's, whoever writes it down.
                    persons: !d.proposed && (by.person || e.re.is_some()),
                },
                made: e.ts,
                moved: e.ts,
                phase: if d.proposed {
                    GoalPhase::Proposed
                } else {
                    GoalPhase::Open
                },
                answers,
                asked: Asked::None,
                course: Course::None,
                resumed: None,
                links: Vec::new(),
                said: None,
                waits: BTreeMap::new(),
                versions: vec![Version {
                    from: e.id.clone(),
                    by: e.actor.id.clone(),
                    at: e.ts,
                    why: None,
                    accepted: false,
                    accepted_at: None,
                    checked: None,
                }],
                start: e.re.clone(),
                order: Vec::new(),
                ended: None,
                reopened: None,
                asked_first: None,
                words_refused: None,
            },
        );
    }

    /// The goal `id` and how the writer of `e` stands to it.
    fn goal_for(&mut self, id: &str, e: &Event) -> Option<(&mut Goal, By)> {
        let by = self.goal_by(&e.actor, self.goals.get(id));
        Some((self.goals.get_mut(id)?, by))
    }

    /// Who checks the proposed goal before the person's yes (#2823): the named lead of its
    /// project. `None` where nobody is named, or the goal's own lead is that one.
    pub fn goal_checker(&self, goal: &Goal) -> Option<String> {
        let lead = self.project_lead(&goal.project)?;
        let own = goal.answers.lead().map(|l| self.running_now(l));
        (own.as_ref() != Some(&lead)).then_some(lead)
    }

    /// Only the goal's checker checks it, the version that stands, once.
    fn goal_checked(&mut self, e: &Event, d: &crate::event::GoalChecked) {
        let lead = |g: &Goal| self.goal_checker(g).as_deref() == Some(e.actor.id.as_str());
        if e.actor.kind != ActorKind::Agent || !self.goals.get(&d.goal).is_some_and(lead) {
            return;
        }
        if let Some((g, by)) = self.goal_for(&d.goal, e)
            && d.version == g.words.version
            && g.phase.next(&PhaseEvent::Check, by).is_some()
            && let Some(v) = g.versions.last_mut()
            && v.checked.is_none()
        {
            v.checked = Some(Checked {
                by: e.actor.id.clone(),
                at: e.ts,
                words: d.words.clone(),
            });
        }
    }

    pub(super) fn fold_goals(&mut self, e: &Event, k: &Known) {
        if over_goal_limit(k).is_some() {
            return;
        }
        let re = e.re.as_deref();
        match k {
            Known::GoalWorkflow(_)
            | Known::GoalRoundAsked(_)
            | Known::GoalRoundAnswered(_)
            | Known::GoalSummedUp(_)
            | Known::GoalUnderstood(_)
            | Known::GoalStage(_)
            | Known::GoalPaused(_)
            | Known::GoalResumed(_)
            | Known::GoalNoQuestions(_) => self.fold_course(e, k),
            Known::GoalCreated(d) => self.create_goal(e, d),
            Known::GoalChanged(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e) {
                    g.change(e, d, by);
                }
            }
            Known::GoalChangeProposed(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e) {
                    g.propose(e, d, by);
                }
            }
            Known::GoalChangeAccepted(d) => {
                if let Some(((g, by), re)) = self.goal_for(&d.goal, e).zip(re) {
                    g.accept_change(e, d, re, by);
                }
            }
            Known::GoalChangeRefused(d) => {
                if let Some(((g, by), re)) = self.goal_for(&d.goal, e).zip(re)
                    && let Some(next) = g.asked.next(
                        &AskedEvent::Refuse {
                            re,
                            actor: &e.actor.id,
                        },
                        by,
                    )
                {
                    g.asked = next;
                    // Their no: pressed, or quoted by the coordinator. A writer that takes its
                    // own words back says nothing of them.
                    if by.person || d.words.is_some() {
                        g.words_refused = Some(e.ts);
                    }
                }
            }
            Known::GoalAccepted(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e)
                    && d.version == g.words.version
                    && let Some(next) = g.phase.next(&PhaseEvent::Accept, by)
                {
                    g.phase = next;
                    g.words.persons = true;
                    if let Some(v) = g.versions.last_mut() {
                        v.accepted = true;
                        v.accepted_at.get_or_insert(e.ts);
                    }
                }
            }
            Known::GoalGiven(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e) {
                    g.give(&d.lead, by);
                }
            }
            Known::GoalConfirmed(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e)
                    && by.lead
                    && let Some(next) = g.answers.next(AnswersEvent::Confirm {
                        actor: &e.actor.id,
                        version: d.version,
                        current: g.words.version,
                    })
                {
                    g.answers = next;
                }
            }
            Known::GoalMoved(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e)
                    && (by.person || by.root || by.lead)
                    && !g.phase.ended()
                {
                    g.project = d.project.clone();
                }
            }
            Known::GoalSaid(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e)
                    && by.lead
                    && !g.phase.ended()
                    && !d.text.trim().is_empty()
                {
                    g.said = Some(Said {
                        text: d.text.clone(),
                        by: e.actor.id.clone(),
                        at: e.ts,
                    });
                }
            }
            Known::GoalWaitAdded(d) => {
                let off = self.stages_off;
                if let Some((g, by)) = self.goal_for(&d.goal, e)
                    && (by.person || by.root || by.lead)
                    && !g.phase.ended()
                    // A stage's wait would call the person to what a hub with the switch off
                    // refuses.
                    && !(off && course::is_stage_wait(&d.what))
                {
                    g.waits.insert(
                        e.id.clone(),
                        GoalWait {
                            what: d.what.clone(),
                            on: d.on.clone(),
                            pr: d.pr.clone(),
                            since: d.since.unwrap_or(e.ts),
                        },
                    );
                }
            }
            Known::GoalWaitEnded(_) => {
                let Some(re) = re else { return };
                let Some(id) = (self.goals.iter())
                    .find(|(_, g)| g.waits.contains_key(re))
                    .map(|(id, _)| id.clone())
                else {
                    return;
                };
                // The hub ends a wait when its PR is merged or closed.
                let hub = e.actor.kind == ActorKind::Hub;
                if let Some((g, by)) = self.goal_for(&id, e)
                    && (hub || by.person || by.root || by.lead)
                {
                    g.waits.remove(re);
                }
            }
            Known::GoalCloseProposed(d) => {
                let closing = Closing {
                    id: e.id.clone(),
                    version: d.version,
                    by: e.actor.id.clone(),
                    at: e.ts,
                    reached: d.reached.clone(),
                    left: d.left.clone(),
                };
                if let Some((g, by)) = self.goal_for(&d.goal, e) {
                    g.propose_close(closing, by);
                }
            }
            Known::GoalReturned(d) => {
                if let Some(((g, by), re)) = self.goal_for(&d.goal, e).zip(re)
                    && let Some(next) = g.phase.next(
                        &PhaseEvent::Return {
                            re,
                            actor: &e.actor.id,
                        },
                        by,
                    )
                {
                    g.phase = next;
                }
            }
            Known::GoalClosed(d) => {
                if let Some((g, by)) = self.goal_for(&d.goal, e) {
                    g.close(e, d, by);
                }
            }
            Known::GoalReopened(d) => {
                if let Some(((g, by), re)) = self.goal_for(&d.goal, e).zip(re)
                    && let Some(next) = g.phase.next(&PhaseEvent::Reopen { re }, by)
                {
                    g.phase = next;
                    g.ended = None;
                    g.reopened = Some(e.ts);
                    g.moved = e.ts;
                }
            }
            Known::TaskGoalSet(d) => self.set_task_goal(e, d.goal.as_deref()),
            Known::TaskLooked(d) => self.task_looked(e, d),
            Known::GoalOrdered(_) | Known::TaskOrdered(_) => self.set_order(e, k),
            Known::GoalChecked(d) => self.goal_checked(e, d),
            Known::GoalLinked(d) => {
                if let Some((g, _)) = self.goal_for(&d.goal, e) {
                    set_link(&mut g.links, &d.url, d.title.as_deref(), d.role, d.removed);
                }
            }
            Known::ProjectOrdered(d) => self.order_project(e, d),
            _ => {}
        }
    }

    /// What the hub refuses of a goal event before it is logged; the fold takes it, so that a
    /// log reads the same everywhere.
    pub(crate) fn refuses_goal(&self, k: &Known) -> Option<String> {
        match k {
            Known::GoalCreated(d) if d.project.trim().is_empty() => {
                Some("goal.created needs a project".into())
            }
            Known::GoalGiven(d)
                if !(self.roles.get(self.current(&d.lead)))
                    .is_some_and(|r| is_lead_level(r.level)) =>
            {
                Some(format!("{} is no lead: a goal is given to a lead", d.lead))
            }
            Known::GoalWaitAdded(d)
                if (self.goals.get(&d.goal)).is_some_and(|g| g.waits.len() >= MAX_WAITS) =>
            {
                Some(format!("{} has {MAX_WAITS} open waits already", d.goal))
            }
            Known::GoalWaitAdded(d) => self.refuses_wait_pr(d.pr.as_deref()?),
            _ => None,
        }
    }

    /// The wait ends with its PR, so the PR has to be one that can still end.
    fn refuses_wait_pr(&self, pr: &str) -> Option<String> {
        let number = |(repo, n): (&str, &str)| {
            let n = n.strip_prefix("pr").unwrap_or(n);
            let (owner, name) = repo.split_once('/')?;
            let named = !owner.is_empty() && !name.is_empty() && !name.contains('/');
            n.parse()
                .ok()
                .filter(|_| named)
                .map(|n| (repo.to_string(), n))
        };
        let Some((repo, n)) = pr.split_once('#').and_then(number) else {
            return Some(format!("{pr:?} is no pull request: write owner/repo#n"));
        };
        let seen = self.pr_states.get(&Self::verdict_key(&repo, n))?;
        match seen.state.state {
            PrPhase::Merged => Some(format!("{pr} is merged already")),
            PrPhase::Closed => Some(format!("{pr} is closed already")),
            _ => None,
        }
    }

    /// The open waits that `d` ends, each as (the wait, its goal's project): the PR was merged or
    /// closed. Empty for an observation the fold refuses as late.
    pub fn waits_ended_by(&self, d: &PrState, at: DateTime<Utc>) -> Vec<(String, String)> {
        // The field names a pull request, so either form of it does (#2141).
        let keys = [
            Self::verdict_key(&d.repo, d.pr),
            format!("{}#pr{}", d.repo, d.pr),
        ];
        if !matches!(d.state, PrPhase::Merged | PrPhase::Closed) || !self.takes_pr_state(d, at) {
            return Vec::new();
        }
        let on_it = |w: &&GoalWait| {
            (w.pr.as_deref()).is_some_and(|pr| keys.iter().any(|k| pr.eq_ignore_ascii_case(k)))
        };
        self.goals
            .values()
            .flat_map(|g| {
                let ids = g.waits.iter().filter(|(_, w)| on_it(w));
                ids.map(|(id, _)| (id.clone(), g.project.clone()))
            })
            .collect()
    }

    /// The goal a Start new text stands under: the one written from it, else that of a task
    /// given for it. `true`: it was written from it.
    pub fn goal_of_given(&self, given: &str) -> Option<(&str, bool)> {
        let own = self.goals.iter().find(|(_, g)| {
            g.start.as_deref() == Some(given) && !matches!(g.phase, GoalPhase::Dropped { .. })
        });
        if let Some((id, _)) = own {
            return Some((id, true));
        }
        let linked = self.given_work.get(given)?.agents.values();
        let tasks = || {
            let ids = linked.clone().flat_map(|l| &l.tasks);
            ids.filter_map(|t| self.tasks.get(t))
        };
        // Where the text has open tasks, only they say it: a finished one stays behind as
        // history, under a goal the text may have left.
        let open = tasks().any(|t| !t.state().is_terminal());
        let kept = |goal: &&str| {
            (self.goals.get(*goal)).is_some_and(|g| !matches!(g.phase, GoalPhase::Dropped { .. }))
        };
        tasks()
            .filter(|t| !open || !t.state().is_terminal())
            .filter_map(|t| self.goal_of(t))
            .find(kept)
            .map(|goal| (goal, false))
    }

    fn set_task_goal(&mut self, e: &Event, goal: Option<&str>) {
        let Some(id) = e.task.as_deref() else { return };
        if !(self.tasks.get(id)).is_some_and(|t| self.may_set_goal(&e.actor, t)) {
            return;
        }
        let new = match goal {
            None => None,
            Some(goal) => match self.goals.get(goal).filter(|g| !g.phase.ended()) {
                Some(g) => Some(TaskGoal {
                    goal: goal.into(),
                    since: g.words.version,
                    looked: None,
                }),
                None => return,
            },
        };
        let Some(task) = self.tasks.get_mut(id) else {
            return;
        };
        // The same goal again changes nothing: what the lead said of it stands.
        if task.goal.as_ref().map(|g| &g.goal) != new.as_ref().map(|g| &g.goal) {
            task.goal = new;
            self.goal_moved(id, e.ts);
        }
    }

    fn task_looked(&mut self, e: &Event, d: &TaskLooked) {
        let by = self.goal_by(&e.actor, self.goals.get(&d.goal));
        let current = self.goals.get(&d.goal).map(|g| g.words.version);
        if !by.lead || current != Some(d.version) {
            return;
        }
        let Some(task) = e.task.as_ref().and_then(|id| self.tasks.get_mut(id)) else {
            return;
        };
        let Some(on) = task.goal.as_mut().filter(|g| g.goal == d.goal) else {
            return;
        };
        if d.outcome == LookOutcome::Dropped {
            task.goal = None;
        } else {
            on.looked = Some(Looked {
                version: d.version,
                by: e.actor.id.clone(),
            });
        }
    }
}

/// The most open waits of one goal.
const MAX_WAITS: usize = 20;

/// The roles that answer for goals below the coordinator.
pub(crate) fn is_lead_level(level: Level) -> bool {
    matches!(level, Level::DomainLead | Level::ImplementationLead)
}

#[cfg(test)]
mod tests;
