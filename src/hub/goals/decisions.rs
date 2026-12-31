//! The decisions of the board (#2130): the decisions page, a goal's newest ones, and what the
//! Inbox shows as written down. Which one holds and what may be done with it is asked of
//! `state/decisions.rs`; this file picks, orders and words them.

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::extract::{Query, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{GoalName, name, who};
use crate::hub::{Scope, Shared, error, operator_only, reject};
use crate::state::decisions::{Book, Entry, Kind, Standing, Whose};
use crate::state::{Asked, Goal, GoalPhase, State};

/// The newest of a goal shown on its page.
const ON_THE_PAGE: usize = 3;

#[derive(Serialize)]
pub(in crate::hub) struct Decision {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<String>,
    words: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    noted: Option<Noted>,
    /// The agent of an answer to its team, which is no decision of the person.
    #[serde(rename = "answeredBy", skip_serializing_if = "Option::is_none")]
    answered_by: Option<String>,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<Changes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    was: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    struck: Option<Struck>,
    #[serde(rename = "canStrike", skip_serializing_if = "std::ops::Not::not")]
    can_strike: bool,
    #[serde(rename = "canUndo", skip_serializing_if = "std::ops::Not::not")]
    can_undo: bool,
}

#[derive(Serialize)]
struct Noted {
    by: String,
    said: &'static str,
}

#[derive(Serialize)]
struct Changes {
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<String>,
    words: String,
}

#[derive(Serialize)]
struct Struck {
    id: String,
    at: DateTime<Utc>,
}

/// What an agent wrote down as said by the person, for "What you told your leads".
#[derive(Serialize)]
pub(super) struct NotedLine {
    pub(super) id: String,
    words: String,
    project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<GoalName>,
    by: String,
    said: &'static str,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<NotedTask>,
    /// The `decision.struck` that stands, which "Undo" names.
    #[serde(skip_serializing_if = "Option::is_none")]
    struck: Option<String>,
    #[serde(rename = "canUndo")]
    can_undo: bool,
    /// Whether it holds from now on; absent: its writer was not asked (#2584).
    #[serde(skip_serializing_if = "Option::is_none")]
    standing: Option<bool>,
}

#[derive(Serialize)]
struct NotedTask {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Serialize)]
struct Notes {
    notes: Vec<NotedLine>,
}

#[derive(Serialize)]
pub(super) struct Decisions {
    project: String,
    #[serde(rename = "chatSince", skip_serializing_if = "Option::is_none")]
    chat_since: Option<DateTime<Utc>>,
    counts: Counts,
    open: Vec<Open>,
    groups: Vec<Group>,
    comments: Vec<Comment>,
    #[serde(rename = "byLeads")]
    by_leads: usize,
}

#[derive(Serialize)]
struct Counts {
    open: usize,
    made: usize,
    struck: usize,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Open {
    Ask { ask: String },
    Goal { goal: GoalName, kind: &'static str },
}

#[derive(Serialize)]
struct Group {
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<GroupGoal>,
    decisions: Vec<Decision>,
}

#[derive(Serialize)]
struct GroupGoal {
    id: String,
    text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    reached: bool,
}

#[derive(Serialize)]
struct Comment {
    #[serde(flatten)]
    decision: Decision,
    #[serde(rename = "markedBy")]
    marked_by: String,
}

/// The book read at one moment: what holds, and what each note corrects, are worked out once.
struct Read<'a> {
    state: &'a State,
    book: &'a Book,
    holding: BTreeSet<&'a str>,
    /// The words a note corrects, by that note's id.
    corrected: BTreeMap<&'a str, &'a str>,
}

impl<'a> Read<'a> {
    fn new(state: &'a State, book: &'a Book) -> Self {
        let mut corrected = BTreeMap::new();
        for e in book.entries.values() {
            if let Standing::Corrected { by } = &e.standing {
                corrected.entry(by.as_str()).or_insert(e.words.as_str());
            }
        }
        Read {
            state,
            book,
            holding: book.holding(),
            corrected,
        }
    }

    /// Those `wanted`, newest first.
    fn entries(&self, wanted: impl Fn(&str, &Entry) -> bool) -> Vec<(&'a str, &'a Entry)> {
        let mut all: Vec<_> = (self.book.entries.iter())
            .map(|(id, e)| (id.as_str(), e))
            .filter(|(id, e)| wanted(id, e))
            .collect();
        all.sort_by_key(|(_, e)| std::cmp::Reverse((e.at, e.order())));
        all
    }

    fn goal(&self, e: &'a Entry) -> Option<(&'a str, &'a Goal)> {
        let id = Book::goal_of(self.state, e)?;
        self.state.goals.get(id).map(|g| (id, g))
    }

    /// Shown in a list: it holds, or is crossed out in its place.
    fn shown(&self, id: &str, e: &Entry) -> bool {
        self.holding.contains(id) || matches!(e.standing, Standing::Struck { .. })
    }

    fn decision(&self, id: &str, e: &'a Entry) -> Decision {
        let goal = self.goal(e);
        let version = goal.and_then(|(_, g)| {
            let v = version_at(g, e.at)?;
            (v != g.words.version).then_some(v)
        });
        let changes = e.changes.as_ref().and_then(|c| self.book.entries.get(c));
        let struck = match &e.standing {
            Standing::Struck { strike, at } => Some(Struck {
                id: strike.clone(),
                at: *at,
            }),
            _ => None,
        };
        Decision {
            id: id.into(),
            question: e.question.clone(),
            words: e.words.clone(),
            noted: (e.kind != Kind::Answer).then(|| Noted {
                by: who(&e.by),
                said: said(e),
            }),
            answered_by: (e.whose() == Whose::Agent).then(|| e.by.clone()),
            at: e.at,
            version,
            changes: changes.map(|c| Changes {
                at: c.at,
                question: c.question.clone(),
                words: c.words.clone(),
            }),
            was: self.corrected.get(id).map(|words| words.to_string()),
            struck,
            can_strike: self.book.can_strike_in(id, |i| self.holding.contains(i)),
            can_undo: self.book.can_undo_in(id, |i| self.holding.contains(i)),
        }
    }
}

/// The version of a goal's words that stood at `at`; `None` before the goal.
fn version_at(g: &Goal, at: DateTime<Utc>) -> Option<u32> {
    // `versions` has every one, the current last.
    let stood = g.versions.iter().rposition(|v| v.at <= at)?;
    u32::try_from(stood + 1).ok()
}

fn said(e: &Entry) -> &'static str {
    match e.said.as_deref() {
        Some("chat") | None => "chat",
        Some(_) => "start",
    }
}

/// The decisions of the person in force, per project.
pub(super) fn made(state: &State, book: &Book) -> BTreeMap<String, usize> {
    let read = Read::new(state, book);
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    for id in &read.holding {
        if let Some(e) = book.entries.get(*id)
            && e.whose() != Whose::Agent
        {
            *out.entry(book.project_of(state, e).into()).or_default() += 1;
        }
    }
    out
}

/// The newest decisions of the person on one goal, and how many there are.
pub(super) fn of_goal(state: &State, book: &Book, goal: &str) -> (Vec<Decision>, usize) {
    let read = Read::new(state, book);
    let theirs = |id: &str, e: &Entry| {
        read.holding.contains(id)
            && e.whose() != Whose::Agent
            && Book::goal_of(state, e) == Some(goal)
    };
    let all = read.entries(theirs);
    let newest = all.iter().take(ON_THE_PAGE);
    (
        newest.map(|(id, e)| read.decision(id, e)).collect(),
        all.len(),
    )
}

/// What an agent wrote down as said by the person since there are goals, newest first: what
/// holds, and what the person said is wrong. Older chat answers are on the decisions page only:
/// nobody was asked to look at them.
pub(super) fn noted(state: &State, book: &Book) -> Vec<NotedLine> {
    let first = |g: &Goal| g.versions.first().map(|v| v.at);
    let Some(since) = state.goals.values().filter_map(first).min() else {
        return Vec::new();
    };
    let read = Read::new(state, book);
    let theirs =
        |id: &str, e: &Entry| read.shown(id, e) && e.whose() == Whose::Chat && e.at >= since;
    (read.entries(theirs).into_iter())
        .map(|(id, e)| NotedLine {
            id: id.into(),
            words: e.words.clone(),
            project: book.project_of(state, e).into(),
            goal: read.goal(e).map(|(id, g)| name(id, g)),
            by: who(&e.by),
            said: said(e),
            at: e.at,
            question: e.question.clone(),
            task: e.task.as_ref().map(|id| NotedTask {
                id: id.clone(),
                title: state.tasks.get(id).map(|t| t.title.clone()),
                url: state.tasks.get(id).and_then(|t| t.url.clone()),
            }),
            struck: match &e.standing {
                Standing::Struck { strike, .. } => Some(strike.clone()),
                _ => None,
            },
            can_undo: book.can_undo_in(id, |i| read.holding.contains(i)),
            standing: e.holds,
        })
        .collect()
}

impl NotedLine {
    pub(super) fn is_struck(&self) -> bool {
        self.struck.is_some()
    }

    /// An answer to one case: it is among all the notes, and does not stand open.
    pub(super) fn is_of_one_case(&self) -> bool {
        self.standing == Some(false)
    }
}

/// `GET /board/goals/notes`: all of them, of every project.
pub(in crate::hub) async fn get_notes(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let hub = hub.lock().unwrap();
    let book = match hub.book.read() {
        Ok(book) => book,
        Err(why) => return error(StatusCode::SERVICE_UNAVAILABLE, &why),
    };
    let notes = noted(&hub.state, book);
    axum::Json(Notes { notes }).into_response()
}

/// The questions and goals of `project` that wait for a decision: what `GoalProject` counts.
fn open(state: &State, project: &str) -> Vec<Open> {
    let mut out: Vec<Open> = (state.asks.iter())
        .filter(|(_, a)| (state.operators_open(a)).is_some_and(|a| a.project == project))
        .map(|(id, _)| Open::Ask { ask: id.clone() })
        .collect();
    for (id, g) in state.goals.iter().filter(|(_, g)| g.project == project) {
        let kind = if matches!(g.phase(), GoalPhase::Closing(_)) {
            "close"
        } else if matches!(g.asked(), Asked::Waiting(_)) {
            "change"
        } else {
            continue;
        };
        out.push(Open::Goal {
            goal: name(id, g),
            kind,
        });
    }
    out
}

/// The decisions page of `project`; `leads`: the answers of leads to their teams instead of the
/// person's decisions.
pub(super) fn page(state: &State, book: &Book, project: &str, leads: bool) -> Decisions {
    let read = Read::new(state, book);
    let all = read.entries(|_, _| true);
    let chat_since = (all.iter())
        .filter(|(_, e)| e.kind != Kind::Answer)
        .map(|(_, e)| e.at)
        .min();
    let here: Vec<_> = (all.into_iter())
        .filter(|(_, e)| book.project_of(state, e) == project)
        .collect();
    let persons = |e: &Entry| e.whose() != Whose::Agent;
    let holds =
        |id: &str, e: &Entry, theirs: bool| read.holding.contains(id) && persons(e) == theirs;
    let open = open(state, project);
    let counts = Counts {
        open: open.len(),
        made: here.iter().filter(|(id, e)| holds(id, e, true)).count(),
        struck: (here.iter())
            .filter(|(_, e)| matches!(e.standing, Standing::Struck { .. }))
            .count(),
    };
    // By goal, in the order of their newest; the whole project's last.
    let mut groups: Vec<(Option<&str>, Group)> = Vec::new();
    let mut comments = Vec::new();
    for (id, e) in &here {
        if !e.mark.is_decision() {
            // A lead's answer to its team is not the person's, marked or not.
            if e.standing == Standing::Stands && (leads || persons(e)) {
                comments.push(Comment {
                    decision: read.decision(id, e),
                    marked_by: who(e.marked_by.as_deref().unwrap_or_default()),
                });
            }
            continue;
        }
        if !read.shown(id, e) || persons(e) == leads {
            continue;
        }
        let goal = read.goal(e);
        let key = goal.map(|g| g.0);
        let at = groups.iter().position(|g| g.0 == key).unwrap_or_else(|| {
            let goal = goal.map(|(id, g)| GroupGoal {
                id: id.into(),
                text: g.words.text.clone(),
                reached: matches!(g.phase(), GoalPhase::Reached { .. }),
            });
            let decisions = Vec::new();
            groups.push((key, Group { goal, decisions }));
            groups.len() - 1
        });
        groups[at].1.decisions.push(read.decision(id, e));
    }
    groups.sort_by_key(|g| g.0.is_none());
    Decisions {
        project: project.into(),
        chat_since,
        counts,
        open,
        groups: groups.into_iter().map(|g| g.1).collect(),
        comments,
        by_leads: here.iter().filter(|(id, e)| holds(id, e, false)).count(),
    }
}

#[derive(Deserialize)]
pub(in crate::hub) struct DecisionsQuery {
    project: String,
    who: Option<String>,
}

/// `GET /board/goals/decisions?project=[&who=leads]`.
pub(in crate::hub) async fn get_decisions(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<DecisionsQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let hub = hub.lock().unwrap();
    let book = match hub.book.read() {
        Ok(book) => book,
        Err(why) => return error(StatusCode::SERVICE_UNAVAILABLE, &why),
    };
    let leads = q.who.as_deref() == Some("leads");
    axum::Json(page(&hub.state, book, &q.project, leads)).into_response()
}

#[cfg(test)]
mod tests;
