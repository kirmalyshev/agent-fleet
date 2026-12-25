//! Decisions (#2130): every answered question, and what the person said in a chat. They are read
//! off the log, not kept in `State`, which would grow for ever: `Book::apply` is given each event
//! after `State` folded it. A goal is stored on neither: a note names its own, and an answer has
//! that of its task at the time of looking.

// Read by the decisions page and the commands, which come in the steps after the readers (#2130).
#![allow(dead_code)]

use super::*;
use crate::event::{Actor, BOARD_ACTOR, DecisionNoted, over_goal_limit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An `ask.answered`.
    Answer,
    /// An `ask.withdrawn` with `answer`: an agent wrote down what was said in a chat.
    ChatAnswer,
    /// A `decision.noted`: nobody had asked on a card.
    Note,
}

/// Whether a written decision still stands. Table 1, for notes and chat answers; an answer that
/// the operator changed is `Corrected` by the newer one.
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq)]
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
    pub mark: Mark,
}

/// The decisions of a log, by the id of the event that made each.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Book {
    pub entries: BTreeMap<String, Entry>,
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

    /// Whether `id` is a decision in force: it stands, it is a decision, and no standing one
    /// changes it. So there is never more than one that holds in a line of changes.
    pub fn holds(&self, id: &str) -> bool {
        self.holds_without(id, None)
    }

    /// `holds`, as if the entry `without` were not there.
    fn holds_without(&self, id: &str, without: Option<&str>) -> bool {
        let there = |e: &Entry| e.standing == Standing::Stands && e.mark.is_decision();
        self.entries.get(id).is_some_and(there)
            && !(self.entries.iter()).any(|(other, e)| {
                Some(other.as_str()) != without && there(e) && e.changes.as_deref() == Some(id)
            })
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
                    self.answered(e, Kind::Answer, ask, &a.ask, &d.answer);
                }
            }
            Known::AskWithdrawn(d) => {
                let Some((ask, answer)) = e.re.as_deref().zip(d.answer.as_deref()) else {
                    return;
                };
                if let Some(AskState::Withdrawn(w)) = s.asks.get(ask)
                    && w.at == e.ts
                {
                    self.answered(e, Kind::ChatAnswer, ask, &w.ask, answer);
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
                let Some(entry) = e.re.as_ref().and_then(|re| self.entries.get_mut(re)) else {
                    return;
                };
                if entry.kind != Kind::Note
                    && may_mark(s, &e.actor, entry.asker.as_deref())
                    && let Some(next) = entry.mark.next(d.decision, person)
                {
                    entry.mark = next;
                }
            }
            _ => {}
        }
    }

    fn answered(&mut self, e: &Event, kind: Kind, ask_id: &str, ask: &Ask, answer: &str) {
        // A changed answer takes the place of the one before it.
        let correct = StandingEvent::Correct { by: &e.id };
        for entry in self.entries.values_mut() {
            if entry.ask.as_deref() == Some(ask_id)
                && let Some(next) = entry.standing.next(correct, false, true)
            {
                entry.standing = next;
            }
        }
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
                changes: None,
                standing: Standing::Stands,
                mark: Mark::Decision,
            },
        );
    }

    fn noted(&mut self, s: &State, e: &Event, d: &DecisionNoted) {
        if e.actor.kind != ActorKind::Agent || d.words.trim().is_empty() {
            return;
        }
        let goal = d.goal.as_ref().map(|g| s.goals.get(g));
        // Its project is its goal's; a goal nobody made is refused.
        let project = match goal {
            None => e.project.clone(),
            Some(Some(g)) => g.project.clone(),
            Some(None) => return,
        };
        // The coordinator, or a lead for its own goals and projects.
        let answers = |g: &Goal| g.answers().lead() == Some(e.actor.id.as_str());
        let own = match goal.flatten() {
            Some(g) => answers(g),
            None => (s.goals.values()).any(|g| g.project == project && answers(g)),
        };
        if !(own || s.is_root(&e.actor.id)) {
            return;
        }
        let writer = |entry: &Entry| s.current(&entry.by) == e.actor.id;
        let again = self.entries.values().any(|x| {
            let same = x.words.trim() == d.words.trim() && x.goal == d.goal && x.project == project;
            same && match x.standing {
                // Struck words are refused from every agent: the way back is Undo.
                Standing::Struck { .. } => true,
                // A retry of the same writer.
                Standing::Stands => writer(x) && x.said.as_deref() == Some(d.said.as_str()),
                Standing::Corrected { .. } => false,
            }
        });
        if again {
            return;
        }
        let mut changes = d.changes.clone();
        let mut corrected = None;
        if let Some(old) = &d.corrects {
            let Some(entry) = self.entries.get(old).filter(|_| self.holds(old)) else {
                return;
            };
            let correct = StandingEvent::Correct { by: &e.id };
            let next = entry.standing.next(correct, false, writer(entry));
            let (Some(next), false) = (next, entry.kind == Kind::Answer) else {
                return;
            };
            // The new one takes the place of the old: it changes what that one changed.
            changes = changes.or_else(|| entry.changes.clone());
            corrected = Some((old.clone(), next));
        }
        if let Some(target) = &d.changes
            && !(self.holds_without(target, d.corrects.as_deref())
                && self.entries[target].project == project
                && d.corrects.as_ref() != Some(target))
        {
            return;
        }
        if let Some((old, next)) = corrected
            && let Some(entry) = self.entries.get_mut(&old)
        {
            entry.standing = next;
        }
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
                mark: Mark::Decision,
            },
        );
    }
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

#[cfg(test)]
mod tests;
