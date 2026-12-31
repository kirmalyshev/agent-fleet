//! Decisions (#2130): every answered question, and what the person said in a chat. They are read
//! off the log, not kept in `State`, which would grow for ever: `Book::apply` is given each event
//! after `State` folded it. A goal is stored on neither: a note names its own, and an answer has
//! that of its task at the time of looking.

// Read by the decisions page and the commands, which come in the steps after the readers (#2130).
#![allow(dead_code)]

use super::*;
use crate::event::{Actor, BOARD_ACTOR, DecisionNoted, over_goal_limit};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// An `ask.answered`.
    Answer,
    /// An `ask.withdrawn` with `answer`: an agent wrote down what was said in a chat.
    ChatAnswer,
    /// A `decision.noted`: nobody had asked on a card.
    Note,
}

/// Whose words a decision is. Only an agent's is no decision of the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    /// The person pressed it.
    Person,
    /// An agent wrote down what the person said in a chat.
    Chat,
    /// An agent's own answer, such as a lead's to its team.
    Agent,
}

/// Whether a written decision still stands. Table 1, for notes and chat answers; an answer that
/// the operator changed is `Corrected` by the newer one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Standing {
    Stands,
    /// Only the newer words are shown: the end.
    Corrected {
        by: String,
    },
    /// Crossed out in its place, until the person takes the strike back.
    Struck {
        /// The `decision.struck`.
        strike: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StandingEvent<'a> {
    /// A note by the same writer that names it in `corrects`.
    Correct {
        by: &'a str,
    },
    Strike {
        id: &'a str,
        at: DateTime<Utc>,
    },
    Restore {
        re: &'a str,
    },
}

impl Standing {
    /// The transition table; `writer`: the actor wrote the entry. `None`: refused. Whether the
    /// other decisions allow it is the book's to say.
    pub fn next(&self, e: StandingEvent, person: bool, writer: bool) -> Option<Standing> {
        use StandingEvent as E;
        Some(match (self, e) {
            (Self::Stands, E::Correct { by }) if writer => Self::Corrected { by: by.into() },
            (Self::Stands, E::Strike { id, at }) if person => Self::Struck {
                strike: id.into(),
                at,
            },
            (Self::Struck { strike, .. }, E::Restore { re }) if person && re == strike => {
                Self::Stands
            }
            _ => return None,
        })
    }
}

/// Whether an answer is a decision, or only a question or a comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mark {
    Decision,
    Comment,
    /// The person said which: only they change it again.
    Settled {
        decision: bool,
    },
}

impl Mark {
    /// The transition table of `answer.marked`. `None`: refused, or nothing to change.
    pub fn next(self, decision: bool, person: bool) -> Option<Mark> {
        Some(match (self, decision) {
            _ if person => Self::Settled { decision },
            (Self::Decision, false) => Self::Comment,
            (Self::Comment, true) => Self::Decision,
            _ => return None,
        })
    }

    pub fn is_decision(self) -> bool {
        matches!(self, Self::Decision | Self::Settled { decision: true })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub kind: Kind,
    pub project: String,
    /// The goal a note names; `None` for an answer, which has its task's.
    pub goal: Option<String>,
    pub task: Option<String>,
    /// The `ask.raised` it answers.
    pub ask: Option<String>,
    pub asker: Option<String>,
    /// Who wrote the event: the person, or the agent that answered or wrote it down.
    pub by: String,
    pub at: DateTime<Utc>,
    pub words: String,
    pub question: Option<String>,
    /// `chat`, or the Start new text; `None` for an answer.
    pub said: Option<String>,
    /// The earlier decision that no longer holds while this one stands.
    pub changes: Option<String>,
    pub standing: Standing,
    /// Whether what was said holds from now on (#2584), as its writer said; `None`: not said,
    /// as of a press on a card and of all written before. (`standing` above is stands or struck.)
    #[serde(default)]
    pub holds: Option<bool>,
    pub mark: Mark,
    /// Who last marked it a decision or a comment.
    #[serde(default)]
    pub marked_by: Option<String>,
    /// What it is one line with, named by the first of it: an answer with the newer answers of
    /// its question, and every note that names one of the line in `changes`.
    line: String,
    /// Its place among the entries, as the log has them.
    order: usize,
}

impl Entry {
    /// Its place among the entries, as the log has them.
    pub fn order(&self) -> usize {
        self.order
    }

    /// It stands and is a decision: what it changes no longer holds.
    fn counts(&self) -> bool {
        self.standing == Standing::Stands && self.mark.is_decision()
    }

    /// Every page asks here whose it is.
    pub fn whose(&self) -> Whose {
        match self.kind {
            Kind::ChatAnswer | Kind::Note => Whose::Chat,
            Kind::Answer if self.by == BOARD_ACTOR => Whose::Person,
            Kind::Answer => Whose::Agent,
        }
    }
}

/// What a note comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Taking {
    /// Its writer sent the same words before: that note stands, and nothing is added.
    Again(String),
    New {
        project: String,
        /// The note it takes the place of.
        corrects: Option<String>,
        changes: Option<String>,
        line: Option<String>,
    },
}

/// The decisions of a log, by the id of the event that made each.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Book {
    pub entries: BTreeMap<String, Entry>,
}

/// How much of a note a refusal quotes, in characters: it has to fit a phone's screen.
const QUOTED: usize = 80;

/// A refusal, with why where there is something to name.
pub(crate) fn because(refused: &str, why: Option<String>) -> String {
    match why {
        Some(why) => format!("{refused}: {why}"),
        None => refused.into(),
    }
}

impl Book {
    /// The state and the decisions of a log.
    pub fn fold<'a>(events: impl IntoIterator<Item = &'a Event>) -> (State, Book) {
        let (mut s, mut book) = (State::default(), Book::default());
        for e in events {
            s.apply(e);
            book.apply(&s, e);
        }
        (s, book)
    }

    /// Whether `id` is the decision in force of its line: the newest of it that stands and is a
    /// decision. So never more than one of a line holds, whatever came in which order.
    pub fn holds(&self, id: &str) -> bool {
        self.entries
            .get(id)
            .is_some_and(|e| self.in_force(&e.line, None) == Some(id))
    }

    /// Every id that `holds`, read in one pass.
    pub fn holding(&self) -> BTreeSet<&str> {
        let mut lines: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
        for (id, e) in self.entries.iter().filter(|(_, e)| e.counts()) {
            let held = lines.entry(&e.line).or_insert((e.order, id));
            if e.order > held.0 {
                *held = (e.order, id);
            }
        }
        lines.into_values().map(|(_, id)| id).collect()
    }

    /// Whether the person may strike `id` out: a note, or an answer told in chat, that holds.
    pub fn can_strike(&self, id: &str) -> bool {
        self.can_strike_in(id, |i| self.holds(i))
    }

    /// [`Book::can_strike`] for one who has worked out what holds.
    pub fn can_strike_in(&self, id: &str, holds: impl Fn(&str) -> bool) -> bool {
        self.entries.get(id).is_some_and(|e| e.kind != Kind::Answer) && holds(id)
    }

    /// Whether the person may take the strike of `id` back: what it changes still holds.
    pub fn can_undo(&self, id: &str) -> bool {
        self.can_undo_in(id, |i| self.holds(i))
    }

    /// [`Book::can_undo`] for one who has worked out what holds.
    pub fn can_undo_in(&self, id: &str, holds: impl Fn(&str) -> bool) -> bool {
        self.entries.get(id).is_some_and(|e| {
            matches!(e.standing, Standing::Struck { .. })
                && e.changes.as_ref().is_none_or(|c| holds(c))
        })
    }

    /// The entry of `line` that holds, as if the entry `without` were not there.
    fn in_force(&self, line: &str, without: Option<&str>) -> Option<&str> {
        (self.entries.iter())
            .filter(|(id, e)| e.line == line && e.counts() && Some(id.as_str()) != without)
            .max_by_key(|(_, e)| e.order)
            .map(|(id, _)| id.as_str())
    }

    /// The goal of an entry now: the one a note names, else its task's.
    pub fn goal_of<'a>(s: &'a State, e: &'a Entry) -> Option<&'a str> {
        let task = || e.task.as_ref().and_then(|t| s.tasks.get(t));
        (e.goal.as_deref()).or_else(|| task().and_then(|t| s.goal_of(t)))
    }

    /// Why `id` does not hold, naming the note in the way, with that note's id for an agent
    /// (`ids`); `None` where `id` does hold, so nothing is in its way.
    pub fn in_the_way(&self, id: &str, ids: bool) -> Option<String> {
        let Some(e) = self.entries.get(id) else {
            return Some("there is no decision by that id".into());
        };
        let by = match &e.standing {
            Standing::Struck { .. } => return Some("it is struck out".into()),
            Standing::Corrected { by } => Some(by.as_str()),
            Standing::Stands => self.in_force(&e.line, None),
        };
        if by == Some(id) {
            return None;
        }
        let Some((by, x)) = by.and_then(|by| Some((by, self.entries.get(by)?))) else {
            return Some("it is marked a question or a comment".into());
        };
        let words = match x.words.char_indices().nth(QUOTED) {
            Some((cut, _)) => format!("{}…", &x.words[..cut]),
            None => x.words.clone(),
        };
        let named = if ids {
            format!(" ({by})")
        } else {
            String::new()
        };
        Some(format!("\"{words}\"{named} holds in its place"))
    }

    /// The project of an entry now: its goal can have moved to another since it was written.
    pub fn project_of<'a>(&self, s: &'a State, e: &'a Entry) -> &'a str {
        Self::goal_of(s, e)
            .and_then(|g| s.goals.get(g))
            .map_or(&e.project, |g| &g.project)
    }

    /// Folds `e`, which `s` has folded already.
    pub fn apply(&mut self, s: &State, e: &Event) {
        let (Body::Known(k), TYPE_VERSION) = (&e.body, e.v) else {
            return;
        };
        if over_goal_limit(k).is_some() {
            return;
        }
        let person = e.actor.kind == ActorKind::Human && e.actor.id == BOARD_ACTOR;
        match k {
            Known::AskAnswered(d) => {
                let Some(ask) = e.re.as_deref() else { return };
                // Only an answer the ask's own table took.
                if let Some(AskState::Answered(a)) = s.asks.get(ask)
                    && a.at == e.ts
                    && a.msg == d.msg
                {
                    self.answered(e, Kind::Answer, ask, &a.ask, &d.answer, None);
                }
            }
            Known::AskWithdrawn(d) => {
                let Some((ask, answer)) = e.re.as_deref().zip(d.answer.as_deref()) else {
                    return;
                };
                if let Some(AskState::Withdrawn(w)) = s.asks.get(ask)
                    && w.at == e.ts
                {
                    self.answered(e, Kind::ChatAnswer, ask, &w.ask, answer, d.standing);
                }
            }
            Known::DecisionNoted(d) => self.noted(s, e, d),
            Known::DecisionStruck(_) => {
                let Some(re) = e.re.as_deref() else { return };
                // Only a decision that holds is struck out, and only one that was written down.
                if !self.holds(re) {
                    return;
                }
                let strike = StandingEvent::Strike {
                    id: &e.id,
                    at: e.ts,
                };
                if let Some(entry) = self.entries.get_mut(re)
                    && entry.kind != Kind::Answer
                    && let Some(next) = entry.standing.next(strike, person, false)
                {
                    entry.standing = next;
                }
            }
            Known::DecisionRestored(_) => {
                let Some(re) = e.re.as_deref() else { return };
                let restore = StandingEvent::Restore { re };
                let found = self.entries.iter().find_map(|(id, entry)| {
                    let next = entry.standing.next(restore, person, false)?;
                    Some((id.clone(), next, entry.changes.clone()))
                });
                let Some((id, next, changes)) = found else {
                    return;
                };
                // What it changes must still hold, or two of one line would.
                if changes.is_some_and(|c| !self.holds(&c)) {
                    return;
                }
                if let Some(entry) = self.entries.get_mut(&id) {
                    entry.standing = next;
                }
            }
            Known::AnswerMarked(d) => {
                let Some(re) = e.re.as_deref() else { return };
                let Ok(next) = self.marked(s, &e.actor, re, d.decision) else {
                    return;
                };
                if let Some(entry) = self.entries.get_mut(re) {
                    entry.mark = next;
                    entry.marked_by = Some(e.actor.id.clone());
                }
            }
            _ => {}
        }
    }

    /// The mark `actor` gives the answer `re`, or why it may not: what the fold takes and what
    /// the hub refuses.
    pub fn marked(
        &self,
        s: &State,
        actor: &Actor,
        re: &str,
        decision: bool,
    ) -> Result<Mark, &'static str> {
        let entry = self.entries.get(re).ok_or("there is no such answer")?;
        if entry.kind == Kind::Note {
            return Err("a note is not marked");
        }
        if !may_mark(s, actor, entry.asker.as_deref()) {
            return Err("only the asker, a lead above it, the coordinator or the operator may");
        }
        let person = actor.kind == ActorKind::Human && actor.id == BOARD_ACTOR;
        let Some(next) = entry.mark.next(decision, person) else {
            return Err(match entry.mark {
                Mark::Settled { .. } => "the operator has said which it is: only they change it",
                _ => "it is marked so already",
            });
        };
        Ok(next)
    }

    fn answered(
        &mut self,
        e: &Event,
        kind: Kind,
        ask_id: &str,
        ask: &Ask,
        answer: &str,
        holds: Option<bool>,
    ) {
        // A changed answer takes the place of the one before it, and its line.
        let old = (self.entries.iter())
            .find(|(_, x)| x.ask.as_deref() == Some(ask_id) && x.standing == Standing::Stands)
            .map(|(id, x)| (id.clone(), x.line.clone(), x.changes.clone()));
        let correct = StandingEvent::Correct { by: &e.id };
        if let Some(entry) = old.as_ref().and_then(|(id, ..)| self.entries.get_mut(id))
            && let Some(next) = entry.standing.next(correct, false, true)
        {
            entry.standing = next;
        }
        // The newest word of the person takes over what holds in the line, else what the old
        // answer stood on.
        let (line, changes) = match old {
            Some((_, line, stood_on)) => {
                let holds = self.in_force(&line, None).map(str::to_string);
                (line, holds.or(stood_on))
            }
            None => (e.id.clone(), None),
        };
        let order = self.entries.len();
        self.entries.insert(
            e.id.clone(),
            Entry {
                kind,
                project: ask.project.clone(),
                goal: None,
                task: ask.task.clone(),
                ask: Some(ask_id.into()),
                asker: Some(ask.by.clone()),
                by: e.actor.id.clone(),
                at: e.ts,
                words: answer.into(),
                question: Some(ask.question.clone()),
                said: None,
                changes,
                standing: Standing::Stands,
                holds,
                mark: Mark::Decision,
                marked_by: None,
                line,
                order,
            },
        );
    }

    /// What a note `d` of `actor` in `project` comes to, or why it is not taken: what the fold
    /// takes and what the hub refuses.
    pub fn takes_note(
        &self,
        s: &State,
        actor: &Actor,
        project: &str,
        d: &DecisionNoted,
    ) -> Result<Taking, String> {
        if actor.kind != ActorKind::Agent || d.words.trim().is_empty() {
            return Err("only an agent writes down what was said, and not nothing".into());
        }
        let goal = d.goal.as_ref().map(|g| s.goals.get(g));
        // Its project is its goal's; a goal nobody made is refused.
        let project = match goal {
            None => project,
            Some(Some(g)) => g.project.as_str(),
            Some(None) => return Err("there is no such goal".into()),
        };
        // The coordinator, or a lead for its own goals and projects.
        let answers = |g: &Goal| g.answers().lead() == Some(actor.id.as_str());
        let own = match goal.flatten() {
            Some(g) => answers(g),
            None => (s.goals.values()).any(|g| g.project == project && answers(g)),
        };
        if !(own || s.is_root(&actor.id)) {
            return Err(
                "only the coordinator writes it down, or a lead for its own goals and the \
                 projects of them"
                    .into(),
            );
        }
        let writer = |entry: &Entry| s.current(&entry.by) == actor.id;
        let question = asked(&d.question);
        // The one it corrects is left out: a note may put right only what it changes.
        let mut retried = None;
        for (id, x) in &self.entries {
            let same = d.corrects.as_ref() != Some(id)
                && x.words.trim() == d.words.trim()
                && x.goal == d.goal
                && self.project_of(s, x) == project;
            if !same {
                continue;
            }
            let theirs = asked(&x.question);
            match x.standing {
                // Struck words are refused from every agent: the way back is Undo. Leaving the
                // question out does not get round it.
                Standing::Struck { .. }
                    if theirs == question || theirs.is_none() || question.is_none() =>
                {
                    return Err("the operator struck these words out: Undo is the way back".into());
                }
                // A retry of the same writer.
                Standing::Stands
                    if theirs == question
                        && writer(x)
                        && x.said.as_deref() == Some(d.said.as_str()) =>
                {
                    retried = Some(id.clone());
                }
                _ => {}
            }
        }
        if let Some(id) = retried {
            return Ok(Taking::Again(id));
        }
        let mut old = None;
        if let Some(id) = &d.corrects {
            let Some(entry) = self.entries.get(id).filter(|_| self.holds(id)) else {
                let why = self.in_the_way(id, true);
                return Err(because("only a decision that holds can be corrected", why));
            };
            // The id of the note is not known yet; the fold names it.
            let correct = StandingEvent::Correct { by: "" };
            if entry.kind == Kind::Answer
                || entry.standing.next(correct, false, writer(entry)).is_none()
            {
                return Err(
                    "only the one who wrote a note corrects it, and no answer of a card".into(),
                );
            }
            old = Some((id.clone(), entry.changes.clone(), entry.line.clone()));
        }
        // The new one takes the place of the old: it changes what that one changed, unless it
        // names another, and then it is of that one's line.
        let kept = old.as_ref().and_then(|(_, changes, _)| changes.clone());
        let changes = d.changes.clone().or_else(|| kept.clone());
        let mut line = old.as_ref().map(|(.., line)| line.clone());
        if let Some(target) = &changes
            && changes != kept
        {
            let Some(to) = self.entries.get(target) else {
                return Err("there is no decision to change by that id".into());
            };
            if d.corrects.as_ref() == Some(target)
                || self.in_force(&to.line, d.corrects.as_deref()) != Some(target.as_str())
            {
                let why = self.in_the_way(target, true);
                return Err(because("only a decision that holds can be changed", why));
            }
            if to.whose() == Whose::Agent {
                return Err("an answer of an agent is no decision of the operator".into());
            }
            if self.project_of(s, to) != project {
                return Err("that decision is of another project".into());
            }
            line = Some(to.line.clone());
        }
        Ok(Taking::New {
            project: project.into(),
            corrects: old.map(|o| o.0),
            changes,
            line,
        })
    }

    fn noted(&mut self, s: &State, e: &Event, d: &DecisionNoted) {
        let Ok(Taking::New {
            project,
            corrects,
            changes,
            line,
        }) = self.takes_note(s, &e.actor, &e.project, d)
        else {
            return;
        };
        if let Some(entry) = corrects.and_then(|id| self.entries.get_mut(&id)) {
            entry.standing = Standing::Corrected { by: e.id.clone() };
        }
        let order = self.entries.len();
        self.entries.insert(
            e.id.clone(),
            Entry {
                kind: Kind::Note,
                project,
                goal: d.goal.clone(),
                task: e.task.clone(),
                ask: None,
                asker: None,
                by: e.actor.id.clone(),
                at: e.ts,
                words: d.words.clone(),
                question: d.question.clone(),
                said: Some(d.said.clone()),
                changes,
                standing: Standing::Stands,
                holds: d.standing,
                mark: Mark::Decision,
                marked_by: None,
                line: line.unwrap_or_else(|| e.id.clone()),
                order,
            },
        );
    }
}

/// The question a note answers; an empty one is none.
fn asked(question: &Option<String>) -> Option<&str> {
    question.as_deref().map(str::trim).filter(|q| !q.is_empty())
}

/// The person, the asker, a lead above the asker, or the coordinator.
fn may_mark(s: &State, actor: &Actor, asker: Option<&str>) -> bool {
    match actor.kind {
        ActorKind::Human => actor.id == BOARD_ACTOR,
        ActorKind::Agent => {
            s.is_root(&actor.id)
                || asker.is_some_and(|a| {
                    let a = s.current(a);
                    a == actor.id || s.chain(a).contains(&actor.id.as_str())
                })
        }
        ActorKind::Host | ActorKind::Hub => false,
    }
}

pub mod search;

#[cfg(test)]
mod tests;
