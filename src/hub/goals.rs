//! What the board shows of goals (#2130, #2191): `board.goals`, and one goal's page. The types
//! are `web/src/goals.ts`. Every count, wait and mark is asked of `state/goals/marks.rs`; this
//! file puts them in order and words them. It reads the state, and the log only for the words of
//! a goal's older versions, by the events the state names. The decisions are read in `decisions`.

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::extract::{Query, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{Hub, Reject, Scope, Shared, error, operator_only, reject};
use crate::event::{BOARD_ACTOR, Body, Known, TaskState};
use crate::pr_lifecycle::PrLifecycle;
use crate::state::decisions::Book;
use crate::state::{
    Answers, AskState, Asked, Goal, GoalPhase, InboxItem, OPERATOR, Reminder, State, Task, TaskRow,
};
use crate::tell::MailState;

pub(super) mod decisions;
mod groups;
mod order;
pub(super) mod press;
pub(super) mod proposals;
pub(super) mod rules;
mod stands;

#[derive(Serialize)]
pub(super) struct GoalsBoard {
    rows: Vec<Row>,
    projects: Vec<Project>,
    /// Their names as the order of projects stands, for the window that changes it.
    order: Vec<String>,
    /// "In order": a page that gets none talks to an older hub.
    #[serde(rename = "inOrder")]
    in_order: order::InOrder,
    sums: stands::Sums,
    #[serde(rename = "byLead")]
    by_lead: Vec<ByLead>,
    leads: Vec<String>,
    counts: BoardCounts,
    inbox: usize,
    waiting: Vec<InboxWait>,
    fresh: Vec<Fresh>,
    /// Questions the coordinator was reminded of and still has not answered.
    unanswered: Vec<Unanswered>,
    /// The work agents propose, outside the Inbox's number.
    suggested: proposals::Suggested,
    /// The goals that wait for the person's yes, a card each in the Inbox.
    proposed: Vec<Fresh>,
    /// The ones the person has not seen on the goals page.
    noted: Vec<decisions::NotedLine>,
    /// How many "All notes" lists.
    #[serde(rename = "notedAll")]
    noted_all: usize,
    /// Why the decisions cannot be read; absent else, also while they are being read.
    #[serde(rename = "decisionsFailed", skip_serializing_if = "Option::is_none")]
    decisions_failed: Option<String>,
    /// Whether the page offers what shows or writes something new: [`crate::writers::WRITERS_ON`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    writes: bool,
}

#[derive(Serialize)]
struct BoardCounts {
    /// The accepted goals that are not ended.
    goals: usize,
    proposed: usize,
    waits: usize,
    still: usize,
    nobody: usize,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
struct Lead {
    agent: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    gone: bool,
    /// How long, where the log says.
    #[serde(rename = "goneSince", skip_serializing_if = "Option::is_none")]
    gone_since: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct Waits {
    n: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    ask: Option<&'static str>,
}

#[derive(Serialize)]
struct Behind {
    works: u32,
    current: u32,
}

#[derive(Serialize)]
struct NotLooked {
    tasks: usize,
    since: u32,
}

#[derive(Serialize)]
struct Row {
    id: String,
    project: String,
    text: String,
    /// The words' version, which "Give to a lead" names (#2881).
    version: u32,
    mark: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    lead: Option<Lead>,
    #[serde(skip_serializing_if = "Option::is_none")]
    behind: Option<Behind>,
    /// When the coordinator was asked for a lead, while the goal still has none that is up.
    #[serde(rename = "askedAt", skip_serializing_if = "Option::is_none")]
    asked_at: Option<DateTime<Utc>>,
    #[serde(rename = "notLooked", skip_serializing_if = "Option::is_none")]
    not_looked: Option<NotLooked>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waits: Option<Waits>,
    tasks: RowTasks,
    way: stands::Way,
    #[serde(skip_serializing_if = "Option::is_none")]
    holds: Option<stands::Holds>,
    moved: DateTime<Utc>,
    #[serde(rename = "stillDays", skip_serializing_if = "Option::is_none")]
    still_days: Option<i64>,
    /// "Not a goal" was pressed and waits for an Undo.
    #[serde(rename = "notAGoal", skip_serializing_if = "Option::is_none")]
    not_a_goal: Option<NotAGoal>,
    /// Its place in its project and in "By lead"; not sent.
    #[serde(skip)]
    rank: u8,
}

#[derive(Serialize)]
struct NotAGoal {
    held: String,
    until: DateTime<Utc>,
}

#[derive(Serialize, Default, Clone, Copy)]
struct RowTasks {
    done: usize,
    all: usize,
    blocked: usize,
}

#[derive(Serialize)]
struct Project {
    name: String,
    /// The agent named to lead it above the leads of its goals (`lead.project`).
    #[serde(skip_serializing_if = "Option::is_none")]
    lead: Option<Lead>,
    decisions: OpenMade,
    #[serde(rename = "noGoal")]
    no_goal: NoGoalCounts,
    reached: usize,
    dropped: usize,
    /// The proposals of work that nobody has decided on.
    #[serde(skip_serializing_if = "is_zero")]
    proposals: usize,
    /// Its Rules screen answers.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rules: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Serialize, Default)]
struct OpenMade {
    open: usize,
    /// Absent while the decision book is being read.
    #[serde(skip_serializing_if = "Option::is_none")]
    made: Option<usize>,
}

#[derive(Serialize, Default)]
struct NoGoalCounts {
    open: usize,
    working: usize,
}

#[derive(Serialize)]
struct ByLead {
    #[serde(skip_serializing_if = "Option::is_none")]
    lead: Option<Lead>,
    goals: Vec<String>,
    #[serde(rename = "noGoalSince", skip_serializing_if = "Option::is_none")]
    no_goal_since: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct GoalName {
    id: String,
    text: String,
}

/// An Inbox item as `/board` sends it: with its task's goal and, where the hub's machine has the
/// repository, the project whose Rules screen answers, for the card's links (#2881).
#[derive(Serialize)]
pub(super) struct Shown {
    #[serde(flatten, serialize_with = "without_unread")]
    item: InboxItem,
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<GoalName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rules: Option<String>,
}

/// The item without what no reader of `/board` uses: `answer.ask`, a second copy of its `ask`
/// (#3114), and the unread fields of `ask` itself (#2405).
fn without_unread<S: serde::Serializer>(item: &InboxItem, s: S) -> Result<S::Ok, S::Error> {
    let mut item = serde_json::to_value(item).map_err(serde::ser::Error::custom)?;
    if let Some(answer) = item["answer"].as_object_mut() {
        answer.remove("ask");
    }
    super::board_fields::leave_out_of_ask(&mut item["ask"]);
    item.serialize(s)
}

#[derive(Serialize)]
struct Pull {
    number: u64,
    url: String,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum InboxKind {
    Close {
        by: String,
    },
    Change {
        by: String,
    },
    Wait {
        what: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pr: Option<Pull>,
        since: DateTime<Utc>,
    },
}

#[derive(Serialize)]
struct InboxWait {
    goal: GoalName,
    #[serde(flatten)]
    kind: InboxKind,
}

#[derive(Serialize)]
struct Fresh {
    id: String,
    project: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    known: Option<String>,
    version: u32,
    by: String,
    at: DateTime<Utc>,
    /// The project lead's check of these words (#2823).
    #[serde(skip_serializing_if = "Option::is_none")]
    checked: Option<FreshCheck>,
}

#[derive(Serialize)]
struct FreshCheck {
    by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    words: Option<String>,
}

#[derive(Serialize)]
struct Unanswered {
    id: String,
    by: String,
    /// The coordinator, whose pane the card opens.
    to: String,
    question: String,
    /// Since when the coordinator has had it.
    since: DateTime<Utc>,
}

/// The questions the coordinator has had for a whole term with no answer
/// ([`State::coordinator_silent_since`] decides), the longest first.
fn unanswered(state: &State, now: DateTime<Utc>) -> Vec<Unanswered> {
    let Some(root) = state.coordinator() else {
        return Vec::new();
    };
    let mut out: Vec<Unanswered> = (state.asks.iter())
        .filter_map(|(id, a)| {
            let AskState::Open(ask) = a else { return None };
            Some(Unanswered {
                since: state.coordinator_silent_since(id, now)?,
                id: id.clone(),
                by: ask.by.clone(),
                to: root.into(),
                question: ask.question.clone(),
            })
        })
        .collect();
    out.sort_by_key(|u| u.since);
    out
}

/// What one pass over the tasks and the questions gives every goal.
struct Index<'a> {
    state: &'a State,
    tasks: BTreeMap<&'a str, Vec<(&'a str, &'a Task)>>,
    questions: BTreeMap<&'a str, usize>,
}

impl<'a> Index<'a> {
    fn new(state: &'a State) -> Self {
        let mut tasks: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (id, task) in &state.tasks {
            if let Some(goal) = state.goal_of(task) {
                tasks.entry(goal).or_default().push((id.as_str(), task));
            }
        }
        let mut questions = BTreeMap::new();
        for goal in state.operator_questions().flatten() {
            *questions.entry(goal).or_default() += 1;
        }
        Index {
            state,
            tasks,
            questions,
        }
    }

    fn tasks(&self, goal: &str) -> &[(&'a str, &'a Task)] {
        self.tasks.get(goal).map_or(&[], Vec::as_slice)
    }

    fn rows(&self, goal: &str) -> impl Iterator<Item = (TaskRow, &'a str, &'a Task)> {
        let all = self.tasks(goal).iter();
        all.filter_map(|(id, t)| Some((self.state.task_row(id, t)?, *id, *t)))
    }

    fn waits(&self, id: &str, g: &Goal) -> usize {
        self.questions.get(id).copied().unwrap_or(0) + State::goal_asks_operator(g)
    }

    fn row(&self, id: &str, g: &Goal, now: DateTime<Utc>) -> Row {
        let mut tasks = RowTasks::default();
        let mut in_work = 0;
        for (row, ..) in self.rows(id) {
            tasks.all += 1;
            match row {
                TaskRow::Done => tasks.done += 1,
                TaskRow::Blocked => tasks.blocked += 1,
                TaskRow::InWork => in_work += 1,
                TaskRow::NotStarted => {}
            }
        }
        let marks = self.state.goal_marks(id, now);
        let proposed = *g.phase() == GoalPhase::Proposed;
        let n = self.waits(id, g);
        let ask = match g.phase() {
            GoalPhase::Proposed => Some("accept"),
            GoalPhase::Closing(_) => Some("close"),
            _ if matches!(g.asked(), Asked::Waiting(_)) => Some("change"),
            _ => None,
        };
        let holds = stands::holds(self.state, id, now);
        // Only a proposed goal stands nowhere, and keeps the mark of its questions and tasks.
        let mark = if let Some(h) = &holds {
            h.mark
        } else if n > 0 {
            "asking"
        } else if in_work > 0 {
            "working"
        } else if tasks.blocked > 0 {
            "stuck"
        } else if tasks.all == 0 {
            "none"
        } else {
            "idle"
        };
        let current = g.words.version;
        let behind = (self.state.goal_works_to(id)).map(|works| Behind { works, current });
        let unlooked = self.tasks(id).iter().filter(|(_, t)| g.not_looked(t));
        let not_looked = Some(unlooked.count())
            .filter(|n| *n > 0 && behind.is_none())
            .map(|tasks| NotLooked {
                tasks,
                since: current,
            });
        let rank = State::goal_rank(n, g, marks);
        Row {
            id: id.into(),
            project: g.project.clone(),
            text: g.words.text.clone(),
            version: g.words.version,
            mark,
            asked_at: lead_of(self.state, g, now)
                .is_none_or(|l| l.gone)
                .then(|| asked_at(self.state, id, g))
                .flatten(),
            lead: lead_of(self.state, g, now),
            behind,
            not_looked,
            waits: (n > 0 || proposed).then_some(Waits { n, ask }),
            tasks,
            way: stands::way(self.state, self.rows(id).map(|(_, task, _)| task), now),
            holds,
            moved: g.moved,
            still_days: marks.does_not_move.then(|| (now - g.moved).num_days()),
            not_a_goal: None,
            rank,
        }
    }
}

fn lead_of(state: &State, g: &Goal, now: DateTime<Utc>) -> Option<Lead> {
    Some(as_lead(state, g.answers().lead()?, now))
}

/// The project lead one can turn to: a gone one is shown as nobody, as its questions go.
fn project_lead(state: &State, project: &str, now: DateTime<Utc>) -> Option<Lead> {
    Some(as_lead(state, state.project_leads.get(project)?, now)).filter(|l| !l.gone)
}

/// `agent` as the page draws a lead: who runs its work now.
fn as_lead(state: &State, agent: &str, now: DateTime<Utc>) -> Lead {
    let agent = &*state.running_now(agent);
    let gone = state.agent_gone(agent, now);
    Lead {
        agent: agent.into(),
        gone: gone.is_some(),
        gone_since: gone.flatten(),
    }
}

/// When "Give to a lead" was last pressed with the coordinator to choose (#2881), as far as the
/// tells the state still holds say.
fn asked_at(state: &State, id: &str, g: &Goal) -> Option<DateTime<Utc>> {
    let start = format!("the operator, on {id} \"{}\": ", g.words.text);
    (state.mail.values())
        .filter(|m| m.msg.to == crate::event::COORDINATOR)
        .filter(|m| m.msg.text == format!("{start}{}", press::ASK_FOR_A_LEAD))
        .map(|m| m.msg.since)
        .max()
}

fn name(id: &str, g: &Goal) -> GoalName {
    GoalName {
        id: id.into(),
        text: g.words.text.clone(),
    }
}

/// `by` as the page takes it: `you`, or an agent id.
fn who(by: &str) -> String {
    if by == BOARD_ACTOR { "you" } else { by }.into()
}

/// Who ended a goal, and on which of the person's words (#3306).
#[derive(Debug, Serialize)]
struct PageEnded {
    by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    words: Option<String>,
}

fn ended_by(g: &Goal) -> Option<PageEnded> {
    g.ended.as_ref().map(|e| PageEnded {
        by: who(&e.by),
        words: e.words.clone(),
    })
}

/// `owner/repo#n` of a wait. GitHub's addresses only, here and in `reference`: another forge
/// (#2171) needs the address from the pull request's record.
fn pull(reference: &str) -> Option<Pull> {
    let (repo, n) = reference.split_once('#')?;
    let number = n.parse().ok()?;
    let url = format!("https://github.com/{repo}/pull/{number}");
    Some(Pull { number, url })
}

impl GoalsBoard {
    /// Without the notes the person saw.
    pub(super) fn without_noted(&mut self, seen: &BTreeSet<String>) {
        self.noted
            .retain(|n| !n.is_struck() && !seen.contains(&n.id));
    }
}

/// `board.goals`, also of a fleet with no goal: a page that gets none talks to an older hub.
pub(super) fn board(
    state: &State,
    held: &BTreeMap<String, press::HeldClose>,
    book: Option<&Book>,
    now: DateTime<Utc>,
) -> GoalsBoard {
    let index = Index::new(state);
    let open = || state.goals.iter().filter(|(_, g)| !g.phase().ended());
    let mut rows: Vec<Row> = open().map(|(id, g)| index.row(id, g, now)).collect();
    for row in &mut rows {
        row.not_a_goal = held.get(&row.id).map(|h| NotAGoal {
            held: h.held.clone(),
            until: h.until,
        });
    }
    // What moved last is first among equals.
    rows.sort_by(|a, b| (a.rank, b.moved, &a.id).cmp(&(b.rank, a.moved, &b.id)));
    let mut projects = projects(state, &rows, book);
    for p in &mut projects {
        p.lead = project_lead(state, &p.name, now);
    }
    // The rows go project by project, in the order of the page's sections.
    let at = |name: &str| projects.iter().position(|p| p.name == name);
    rows.sort_by_key(|r| at(&r.project));
    let mut counts = BoardCounts {
        goals: 0,
        proposed: 0,
        waits: 0,
        still: 0,
        nobody: 0,
    };
    let mut waiting = Vec::new();
    let mut fresh = Vec::new();
    let mut asked_for = Vec::new();
    // Ended goals too: a question of a finished task of one is still under it, and the Inbox
    // counts it.
    for (id, g) in &state.goals {
        counts.waits += index.waits(id, g);
    }
    for (id, g) in open() {
        let proposed = *g.phase() == GoalPhase::Proposed;
        if proposed {
            counts.proposed += 1;
        } else {
            let marks = state.goal_marks(id, now);
            counts.goals += 1;
            counts.still += usize::from(marks.does_not_move);
            counts.nobody += usize::from(marks.no_lead.is_some());
        }
        let mut wait = |kind| {
            waiting.push(InboxWait {
                goal: name(id, g),
                kind,
            });
        };
        if let GoalPhase::Closing(c) = g.phase() {
            wait(InboxKind::Close { by: who(&c.by) });
        }
        if let Asked::Waiting(p) = g.asked() {
            wait(InboxKind::Change { by: who(&p.by) });
        }
        for w in g.waits.values().filter(|w| w.on == OPERATOR) {
            wait(InboxKind::Wait {
                what: w.what.clone(),
                pr: w.pr.as_deref().and_then(pull),
                since: w.since,
            });
        }
        if proposed || !g.words.persons {
            let list = if proposed { &mut asked_for } else { &mut fresh };
            list.push(Fresh {
                id: id.clone(),
                project: g.project.clone(),
                text: g.words.text.clone(),
                known: g.words.known.clone(),
                version: g.words.version,
                by: who(&g.words.by),
                at: g.words.at,
                checked: g
                    .versions
                    .last()
                    .and_then(|v| v.checked.as_ref())
                    .map(|c| FreshCheck {
                        by: who(&c.by),
                        words: c.words.clone(),
                    }),
            });
        }
    }
    fresh.sort_by_key(|f| std::cmp::Reverse(f.at));
    asked_for.sort_by_key(|f| std::cmp::Reverse(f.at));
    let noted = book.map_or_else(Vec::new, |b| decisions::noted(state, b));
    let names: Vec<String> = projects.iter().map(|p| p.name.clone()).collect();
    let order = state.projects_standing(&names);
    GoalsBoard {
        order,
        sums: stands::Sums::count(rows.iter().filter_map(|r| r.holds.as_ref())),
        in_order: order::in_order(state, now),
        decisions_failed: None,
        by_lead: by_lead(state, &rows, now),
        leads: state.leads_up(now),
        inbox: state.waits_for_operator(),
        rows,
        projects,
        counts,
        waiting,
        fresh,
        proposed: asked_for,
        unanswered: unanswered(state, now),
        suggested: proposals::suggested(state),
        noted_all: noted.len(),
        noted: noted.into_iter().filter(|n| !n.is_of_one_case()).collect(),
        writes: crate::writers::WRITERS_ON,
    }
}

/// What [`State::projects_shown`] names, with the counts of each.
fn projects(state: &State, rows: &[Row], book: Option<&Book>) -> Vec<Project> {
    let mut all: BTreeMap<&str, Project> = BTreeMap::new();
    fn entry<'a, 'b>(all: &'b mut BTreeMap<&'a str, Project>, name: &'a str) -> &'b mut Project {
        all.entry(name).or_insert_with(|| Project {
            name: name.into(),
            lead: None,
            decisions: OpenMade::default(),
            no_goal: NoGoalCounts::default(),
            reached: 0,
            dropped: 0,
            proposals: 0,
            rules: false,
        })
    }
    for g in state.goals.values() {
        match g.phase() {
            GoalPhase::Reached { .. } => entry(&mut all, &g.project).reached += 1,
            GoalPhase::Dropped { .. } => entry(&mut all, &g.project).dropped += 1,
            _ => {}
        }
        // A goal that asks to be closed or changed is an open decision.
        let asks =
            matches!(g.phase(), GoalPhase::Closing(_)) || matches!(g.asked(), Asked::Waiting(_));
        if asks {
            entry(&mut all, &g.project).decisions.open += 1;
        }
    }
    for p in state.proposals.values() {
        if p.state == crate::state::WorkProposalState::Made {
            entry(&mut all, &p.project).proposals += 1;
        }
    }
    for ask in state.asks.values().filter_map(|a| state.operators_open(a)) {
        entry(&mut all, &ask.project).decisions.open += 1;
    }
    for (id, task) in &state.tasks {
        if task.state().is_terminal() || state.goal_of(task).is_some() {
            continue;
        }
        let no_goal = &mut entry(&mut all, &task.project).no_goal;
        no_goal.open += 1;
        no_goal.working += usize::from(state.task_row(id, task) == Some(TaskRow::InWork));
    }
    let mut out = Vec::new();
    for name in state.projects_shown(rows.iter().map(|r| r.project.as_str())) {
        entry(&mut all, name);
        out.extend(all.remove(name));
    }
    if let Some(book) = book {
        let made = decisions::made(state, book);
        for project in &mut out {
            project.decisions.made = Some(made.get(&project.name).copied().unwrap_or(0));
        }
    }
    out
}

/// The goals nobody answers for, then each lead: those with something for the person, those
/// whose goal does not move or who have none, then the rest.
fn by_lead(state: &State, rows: &[Row], now: DateTime<Utc>) -> Vec<ByLead> {
    let mut nobody = Vec::new();
    let mut leads: Vec<(u8, ByLead)> = Vec::new();
    for row in rows {
        let Some(lead) = &row.lead else {
            nobody.push(row.id.clone());
            continue;
        };
        let rank = match row.rank {
            _ if lead.gone => 0,
            0 => 1,
            2 => 2,
            _ => 3,
        };
        let held = leads
            .iter_mut()
            .find(|(_, l)| l.lead.as_ref().is_some_and(|l| l.agent == lead.agent));
        match held {
            Some((was, group)) => {
                *was = (*was).min(rank);
                group.goals.push(row.id.clone());
                // Gone for one goal is gone.
                if let Some(held) = group.lead.as_mut() {
                    held.gone |= lead.gone;
                    held.gone_since = held.gone_since.or(lead.gone_since);
                }
            }
            None => leads.push((
                rank,
                ByLead {
                    lead: Some(lead.clone()),
                    goals: vec![row.id.clone()],
                    no_goal_since: None,
                },
            )),
        }
    }
    for (agent, a) in &state.agents {
        if state.lead_without_goal(agent, now) {
            let lead = Lead {
                agent: agent.clone(),
                gone: false,
                gone_since: None,
            };
            let group = ByLead {
                lead: Some(lead),
                goals: Vec::new(),
                no_goal_since: Some(State::ulid_ts(&a.life)),
            };
            leads.push((2, group));
        }
    }
    leads.sort_by_key(|(rank, _)| *rank);
    let nobody = (!nobody.is_empty()).then_some(ByLead {
        lead: None,
        goals: nobody,
        no_goal_since: None,
    });
    let leads = leads.into_iter().map(|(_, l)| l);
    nobody.into_iter().chain(leads).collect()
}

// ---- One goal's page ----

#[derive(Serialize)]
pub(super) struct GoalPage {
    id: String,
    project: String,
    phase: &'static str,
    /// Of an ended one; absent for one that ended before it was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<PageEnded>,
    words: Words,
    versions: u32,
    waits: usize,
    /// The goal's stages (#3035) as the state holds them: the open round, the summary, a pause.
    #[serde(skip_serializing_if = "crate::state::Course::is_none")]
    course: crate::state::Course,
    /// Whether the page offers to move them: [`crate::writers::STAGES_ON`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stages: bool,
    asks: Vec<PageAsk>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closing: Option<PageClosing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    change: Option<PageChange>,
    /// Whether there is a Rules screen: the project's repository is connected on the hub.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rules: bool,
    #[serde(rename = "forYou")]
    for_you: Vec<ForYou>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lead: Option<Lead>,
    #[serde(skip_serializing_if = "Option::is_none")]
    behind: Option<PageBehind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    said: Option<PageSaid>,
    counts: PageCounts,
    others: Vec<Other>,
    tasks: Vec<PageTask>,
    /// The goal's own links (#2823), web addresses only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    links: Vec<crate::state::Link>,
    /// Where the goal stands on its way; none for a dropped one.
    steps: Vec<Step>,
    #[serde(rename = "projectLead", skip_serializing_if = "Option::is_none")]
    project_lead: Option<Lead>,
    /// Open questions of the goal's tasks that an agent answers, the oldest first.
    between: Vec<LeadAsk>,
    /// The ones an agent answered, the newest first.
    decided: Vec<LeadDecided>,
    /// Whether the page offers what writes something new: [`crate::writers::WRITERS_ON`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    writes: bool,
    /// Both absent while the decision book is being read.
    #[serde(skip_serializing_if = "Option::is_none")]
    decisions: Option<Vec<decisions::Decision>>,
    #[serde(rename = "decisionsAll", skip_serializing_if = "Option::is_none")]
    decisions_all: Option<usize>,
    /// As [`GoalsBoard::decisions_failed`].
    #[serde(rename = "decisionsFailed", skip_serializing_if = "Option::is_none")]
    decisions_failed: Option<String>,
}

/// One step of a goal's way. `mark`: done, now or later.
#[derive(Serialize)]
struct Step {
    is: &'static str,
    mark: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct LeadAsk {
    id: String,
    question: String,
    by: String,
    /// The agent it waits on now.
    to: String,
    since: DateTime<Utc>,
    /// The coordinator was rung about it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    escalated: bool,
    /// Escalated, and `to` is up: it did not answer in time. Not so where the question is with
    /// the coordinator because the one it was for is down.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    silent: bool,
    /// What became of the reminder to `to`; absent: none, or not delivered yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    reminder: Option<Reminded>,
}

/// `read`: when the reminder was read; absent: delivered and not read.
#[derive(Serialize)]
struct Reminded {
    #[serde(skip_serializing_if = "Option::is_none")]
    read: Option<DateTime<Utc>>,
}

fn reminded(state: &State, ask: &crate::state::Ask) -> Option<Reminded> {
    let Reminder::Reminded { tell, .. } = &ask.reminder else {
        return None;
    };
    let fate = |id: &str| state.mail.get(id).map(|m| m.state());
    let mut at = fate(tell.as_deref()?)?;
    if let MailState::Digested { digest } = at {
        at = fate(digest)?;
    }
    match at {
        MailState::Delivered { .. } => Some(Reminded { read: None }),
        MailState::Read { at, .. } => Some(Reminded { read: Some(*at) }),
        _ => None,
    }
}

#[derive(Serialize)]
struct LeadDecided {
    id: String,
    words: String,
    by: String,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    /// The lead's row it was decided by (`ask answer --rule`).
    #[serde(skip_serializing_if = "Option::is_none")]
    rule: Option<String>,
    /// "This was mine to decide" would take: the state keeps the answer's event, and it is not
    /// claimed yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    claimable: bool,
    /// When the person said it was theirs to decide; the lead was told then.
    #[serde(rename = "claimedAt", skip_serializing_if = "Option::is_none")]
    claimed_at: Option<DateTime<Utc>>,
    #[serde(rename = "claimedWords", skip_serializing_if = "Option::is_none")]
    claimed_words: Option<String>,
    /// Who was told of the claim.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    told: Vec<String>,
}

/// Proposed, checked (only where the project has a lead or somebody checked), the person's yes,
/// open, their yes to close. A yes from before its time was kept shows none.
fn steps(state: &State, g: &Goal, now: DateTime<Utc>) -> Vec<Step> {
    let step = |is, mark| Step {
        is,
        mark,
        by: None,
        at: None,
    };
    let (open, close) = match g.phase() {
        GoalPhase::Proposed => ("later", "later"),
        GoalPhase::Open => ("now", "later"),
        GoalPhase::Closing(_) => ("done", "now"),
        GoalPhase::Reached { .. } => ("done", "done"),
        GoalPhase::Dropped { .. } => return Vec::new(),
    };
    let proposed = *g.phase() == GoalPhase::Proposed;
    let checked = g.versions.last().and_then(|v| v.checked.as_ref());
    let mut out = vec![Step {
        by: g.versions.first().map(|v| who(&v.by)),
        at: g.versions.first().map(|v| v.at),
        ..step("proposed", "done")
    }];
    let checking = proposed && checked.is_none() && project_lead(state, &g.project, now).is_some();
    if let Some(c) = checked {
        out.push(Step {
            by: Some(who(&c.by)),
            at: Some(c.at),
            ..step("checked", "done")
        });
    } else if checking {
        out.push(step("checked", "now"));
    }
    let yes = match (g.words.persons, proposed && !checking) {
        (true, _) => "done",
        (false, true) => "now",
        (false, false) => "later",
    };
    let said = Step {
        at: g.versions.iter().find_map(|v| v.accepted_at),
        ..step("yes", yes)
    };
    let closed_at = match g.phase() {
        GoalPhase::Reached { at, .. } => Some(*at),
        _ => None,
    };
    let closing = Step {
        at: closed_at,
        ..step("close", close)
    };
    out.extend([said, step("open", open), closing]);
    out
}

/// The questions of `id`'s tasks between agents: the open ones and the answered ones.
fn leads_asks(state: &State, id: &str) -> (Vec<LeadAsk>, Vec<LeadDecided>) {
    let (mut open, mut decided) = (Vec::new(), Vec::new());
    let under = |ask: &crate::state::Ask| {
        let task = ask.task.as_ref().and_then(|t| state.tasks.get(t));
        task.is_some_and(|t| state.goal_of(t) == Some(id))
    };
    for (ask_id, a) in &state.asks {
        match a {
            AskState::Open(ask) if under(ask) => {
                if let Some(to) = state.answerer(ask) {
                    let escalated = matches!(ask.reminder, Reminder::Escalated { .. });
                    let silent = escalated && state.coordinator() != Some(to.as_str());
                    open.push(LeadAsk {
                        id: ask_id.clone(),
                        question: ask.question.clone(),
                        by: ask.by.clone(),
                        to,
                        since: ask.since,
                        escalated,
                        silent,
                        reminder: reminded(state, ask),
                    });
                }
            }
            AskState::Answered(x) if under(&x.ask) => {
                if let Some(by) = &x.by {
                    decided.push(LeadDecided {
                        id: ask_id.clone(),
                        words: x.answer.clone(),
                        by: by.clone(),
                        at: x.at,
                        why: x.why.clone(),
                        rule: x.rule.clone(),
                        claimable: x.event.is_some() && x.claimed_at.is_none(),
                        claimed_at: x.claimed_at,
                        claimed_words: x.claimed_words.clone(),
                        told: x.claimed_to.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    open.sort_by_key(|a| a.since);
    decided.sort_by_key(|d| std::cmp::Reverse(d.at));
    (open, decided)
}

#[derive(Serialize)]
struct Words {
    version: u32,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    known: Option<String>,
    by: String,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    accepted: bool,
    #[serde(rename = "canAccept", skip_serializing_if = "std::ops::Not::not")]
    can_accept: bool,
}

#[derive(Serialize)]
struct Link {
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pr: Option<Pull>,
    /// The task's id, where the page has to find it among its tasks.
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<String>,
}

#[derive(Serialize)]
struct PageAsk {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    holds: Option<Link>,
}

#[derive(Serialize)]
struct PageClosing {
    proposal: String,
    by: String,
    version: u32,
    at: DateTime<Utc>,
    reached: Vec<String>,
    left: Vec<Link>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
}

#[derive(Serialize)]
struct PageChange {
    proposal: String,
    by: String,
    at: DateTime<Utc>,
    why: String,
    on: u32,
    diff: Diff,
}

#[derive(Serialize)]
struct Diff {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<WasNow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    known: Option<WasNow>,
}

#[derive(Serialize)]
struct WasNow {
    was: Vec<Run>,
    now: Vec<Run>,
}

/// A run of words, with no space at its ends: the page puts one between runs.
#[derive(Debug, Serialize, PartialEq)]
struct Run {
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mark: Option<&'static str>,
}

#[derive(Serialize)]
struct ForYou {
    id: String,
    what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pr: Option<Pull>,
    since: DateTime<Utc>,
    #[serde(rename = "agentGone", skip_serializing_if = "std::ops::Not::not")]
    agent_gone: bool,
}

#[derive(Serialize)]
struct PageBehind {
    #[serde(skip_serializing_if = "Option::is_none")]
    works: Option<u32>,
    #[serde(rename = "toldAt", skip_serializing_if = "Option::is_none")]
    told_at: Option<DateTime<Utc>>,
    #[serde(rename = "notLooked")]
    not_looked: usize,
}

#[derive(Serialize)]
struct PageSaid {
    text: String,
    by: String,
    at: DateTime<Utc>,
}

#[derive(Serialize)]
struct PageCounts {
    done: usize,
    all: usize,
    working: usize,
    blocked: usize,
    todo: usize,
    moved: DateTime<Utc>,
    #[serde(rename = "stillDays", skip_serializing_if = "Option::is_none")]
    still_days: Option<i64>,
}

#[derive(Serialize)]
struct Other {
    id: String,
    what: String,
    on: String,
    since: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    followed: Option<bool>,
}

#[derive(Serialize)]
struct PageTask {
    id: String,
    kind: &'static str,
    title: String,
    since: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pr: Option<Pull>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    #[serde(rename = "notLooked", skip_serializing_if = "std::ops::Not::not")]
    not_looked: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    agents: Vec<TaskAgent>,
}

#[derive(Serialize)]
struct TaskAgent {
    agent: String,
    does: &'static str,
}

/// `owner/repo#n` of an issue or pull request's address.
fn reference(url: &str) -> Option<String> {
    let mut parts = url.strip_prefix("https://github.com/")?.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    let (kind, n) = (parts.next()?, parts.next()?);
    let numbered = matches!(kind, "issues" | "pull") && n.parse::<u64>().is_ok();
    numbered.then(|| format!("{owner}/{repo}#{n}"))
}

/// The task's open pull request, only where it is certain: the task's own address is one, or
/// its owner has this one open task and one open pull request.
fn open_pull(state: &State, task: &Task) -> Option<Pull> {
    let own = task.url.as_deref().filter(|u| u.contains("/pull/"));
    if let Some(own) = own.and_then(reference) {
        let (repo, n) = own.split_once('#')?;
        let key = State::verdict_key(repo, n.parse().ok()?);
        let open = matches!(state.prs.get(&key), Some(PrLifecycle::Open(_)));
        return open.then(|| pull(&key)).flatten();
    }
    let owner = task.owner()?;
    let tasks = state.tasks.values();
    if tasks.filter(|t| t.owner() == Some(owner)).count() != 1 {
        return None;
    }
    let mut theirs = state.prs.iter().filter(
        |(_, life)| matches!(life, PrLifecycle::Open(o) if o.implementer.as_deref() == Some(owner)),
    );
    let (key, _) = theirs.next()?;
    theirs.next().is_none().then(|| pull(key)).flatten()
}

fn link(state: &State, task: &Task) -> Link {
    Link {
        title: task.title.clone(),
        url: task.url.clone(),
        reference: task.url.as_deref().and_then(reference),
        pr: open_pull(state, task),
        task: None,
    }
}

fn diff(g: &Goal, text: &str, known: Option<&str>) -> Diff {
    let now = g.words.known.as_deref();
    Diff {
        text: (g.words.text != text).then(|| compare(&g.words.text, text)),
        known: (now != known).then(|| compare(now.unwrap_or(""), known.unwrap_or(""))),
    }
}

/// The two texts as runs of words: what only `was` has is gone, what only `now` has is new.
fn compare(was: &str, now: &str) -> WasNow {
    let a: Vec<&str> = was.split_whitespace().collect();
    let b: Vec<&str> = now.split_whitespace().collect();
    // The length of the longest common run of words after each pair of places.
    let mut common = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i][j] = if a[i] == b[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let mut out = WasNow {
        was: Vec::new(),
        now: Vec::new(),
    };
    fn push(runs: &mut Vec<Run>, word: &str, mark: Option<&'static str>) {
        match runs.last_mut() {
            Some(run) if run.mark == mark => {
                run.text.push(' ');
                run.text.push_str(word);
            }
            _ => runs.push(Run {
                text: word.into(),
                mark,
            }),
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            push(&mut out.was, a[i], None);
            push(&mut out.now, b[j], None);
            (i, j) = (i + 1, j + 1);
        } else if j == b.len() || (i < a.len() && common[i + 1][j] >= common[i][j + 1]) {
            push(&mut out.was, a[i], Some("gone"));
            i += 1;
        } else {
            push(&mut out.now, b[j], Some("new"));
            j += 1;
        }
    }
    out
}

/// One goal's page; `None`: there is no such goal.
pub(super) fn page(
    state: &State,
    id: &str,
    book: Option<&Book>,
    now: DateTime<Utc>,
) -> Option<GoalPage> {
    let g = state.goals.get(id)?;
    let index = Index::new(state);
    let row = index.row(id, g, now);
    let decided = book.map(|b| decisions::of_goal(state, b, id));
    let phase = match g.phase() {
        GoalPhase::Proposed => "proposed",
        GoalPhase::Open => "open",
        GoalPhase::Closing(_) => "closing",
        GoalPhase::Reached { .. } => "reached",
        GoalPhase::Dropped { .. } => "dropped",
    };
    let mut tasks: Vec<PageTask> = Vec::new();
    let mut counts = PageCounts {
        done: 0,
        all: 0,
        working: 0,
        blocked: 0,
        todo: 0,
        moved: g.moved,
        still_days: row.still_days,
    };
    let mut left = Vec::new();
    for (row_kind, task_id, task) in index.rows(id) {
        counts.all += 1;
        match row_kind {
            TaskRow::Blocked => counts.blocked += 1,
            TaskRow::InWork => counts.working += 1,
            TaskRow::NotStarted => counts.todo += 1,
            TaskRow::Done => counts.done += 1,
        }
        if !task.state().is_terminal() {
            left.push(link(state, task));
        }
        tasks.push(page_task(
            state,
            task_id,
            task,
            row_kind,
            g.not_looked(task),
        ));
    }
    sort_tasks(&mut tasks);
    let ended = g.phase().ended();
    let asks = state.asks.iter().filter_map(|(ask_id, a)| {
        let ask = state.operators_open(a)?;
        let task = ask.task.as_ref().and_then(|t| state.tasks.get(t))?;
        (state.goal_of(task) == Some(id)).then(|| PageAsk {
            id: ask_id.clone(),
            holds: Some(Link {
                task: ask.task.clone(),
                ..link(state, task)
            }),
        })
    });
    let closing = match g.phase() {
        GoalPhase::Closing(c) => Some(PageClosing {
            proposal: c.id.clone(),
            by: who(&c.by),
            version: c.version,
            at: c.at,
            reached: c.reached.clone(),
            left,
            why: c.left.clone(),
        }),
        _ => None,
    };
    let change = match g.asked() {
        Asked::Waiting(p) => Some(PageChange {
            proposal: p.id.clone(),
            by: who(&p.by),
            at: State::ulid_ts(&p.id),
            why: p.why.clone(),
            on: p.on,
            diff: diff(g, &p.text, p.known.as_deref()),
        }),
        Asked::None => None,
    };
    let for_you = g.waits.iter().filter(|(_, w)| w.on == OPERATOR);
    let for_you = for_you.map(|(wait, w)| {
        let implementer = w.pr.as_deref().and_then(|r| {
            let (repo, n) = crate::state::pr_of(r, "")?;
            match state.prs.get(&State::verdict_key(&repo, n))? {
                PrLifecycle::Open(o) => o.implementer.as_deref(),
                _ => None,
            }
        });
        ForYou {
            id: wait.clone(),
            what: w.what.clone(),
            pr: w.pr.as_deref().and_then(pull),
            since: w.since,
            agent_gone: implementer.is_some_and(|a| state.agent_gone(a, now).is_some()),
        }
    });
    let (between, decided_by_leads) = leads_asks(state, id);
    let project_lead = project_lead(state, &g.project, now);
    let lead = lead_of(state, g, now);
    let followed = lead.as_ref().is_some_and(|l| !l.gone);
    let others = g.waits.iter().filter(|(_, w)| w.on != OPERATOR);
    let others = others.map(|(wait, w)| Other {
        id: wait.clone(),
        what: w.what.clone(),
        on: w.on.clone(),
        since: w.since,
        followed: (!followed).then_some(false),
    });
    // The card says it where a lead has not confirmed the words, works to older ones, or has
    // tasks to look at. `works` is what it confirmed, the current version too.
    let works = match g.answers() {
        Answers::Confirmed { version, .. } => Some(*version),
        _ => None,
    };
    let not_looked = state.goal_not_looked(id).len();
    let worked = matches!(g.phase(), GoalPhase::Open | GoalPhase::Closing(_));
    let unsaid = worked && g.answers().lead().is_some() && works != Some(g.words.version);
    // Before the person's yes the interview is the confirming: no line asks for it yet.
    let unsaid = unsaid && !state.course_of(g).before_yes();
    let behind = (unsaid || not_looked > 0).then(|| PageBehind {
        works,
        told_at: told_at(state, id, g),
        not_looked,
    });
    Some(GoalPage {
        decisions_failed: None,
        id: id.into(),
        project: g.project.clone(),
        phase,
        ended: ended_by(g),
        words: Words {
            version: g.words.version,
            text: g.words.text.clone(),
            known: g.words.known.clone(),
            by: who(&g.words.by),
            at: g.words.at,
            accepted: g.versions.last().is_some_and(|v| v.accepted),
            can_accept: !ended && (!g.words.persons || phase == "proposed"),
        },
        versions: g.words.version,
        waits: index.waits(id, g),
        asks: asks.collect(),
        closing,
        change,
        for_you: for_you.collect(),
        lead,
        behind,
        said: g.said.as_ref().map(|s| PageSaid {
            text: s.text.clone(),
            by: s.by.clone(),
            at: s.at,
        }),
        counts,
        others: others.collect(),
        tasks,
        links: g.links.clone(),
        steps: steps(state, g, now),
        project_lead,
        between,
        decided: decided_by_leads,
        course: state.course_of(g).clone(),
        stages: false,
        writes: crate::writers::WRITERS_ON,
        rules: false,
        decisions_all: decided.as_ref().map(|d| d.1),
        decisions: decided.map(|d| d.0),
    })
}

fn page_task(state: &State, id: &str, task: &Task, row: TaskRow, not_looked: bool) -> PageTask {
    let kind = match row {
        TaskRow::Blocked => "blocked",
        TaskRow::InWork => "working",
        TaskRow::NotStarted => "todo",
        TaskRow::Done => "done",
    };
    let agents = task.owner().map(|owner| TaskAgent {
        agent: owner.into(),
        does: "has the task",
    });
    PageTask {
        id: id.into(),
        kind,
        title: task.title.clone(),
        since: task.since,
        url: task.url.clone(),
        reference: task.url.as_deref().and_then(reference),
        pr: open_pull(state, task),
        why: (kind == "blocked")
            .then(|| state.why_blocked(id, task))
            .flatten(),
        not_looked,
        agents: agents.into_iter().collect(),
    }
}

/// Blocked, then in work, not started and done; in each the newest first.
fn sort_tasks(tasks: &mut [PageTask]) {
    let order = |kind| {
        ["blocked", "working", "todo", "done"]
            .iter()
            .position(|k| *k == kind)
    };
    tasks.sort_by(|a, b| (order(a.kind), b.since, &a.id).cmp(&(order(b.kind), a.since, &b.id)));
}

#[derive(Deserialize)]
pub(super) struct GoalQuery {
    id: String,
}

/// `GET /board/goals/goal?id=`.
pub(super) async fn get_goal(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<GoalQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let now = Utc::now();
    let page = {
        let hub = hub.lock().unwrap();
        hub.goal_page(&q.id, now)
    };
    match page {
        Some(page) => axum::Json(page).into_response(),
        None => error(StatusCode::NOT_FOUND, &format!("no goal {}", q.id)),
    }
}

impl Hub {
    /// The projects whose Rules screen answers.
    fn with_rules(&self) -> BTreeSet<String> {
        let dir = self.machine_dir.as_deref();
        dir.map(|d| self.rules_read.connected(d))
            .unwrap_or_default()
    }

    pub(super) fn inbox_shown(&self, items: Vec<InboxItem>) -> Vec<Shown> {
        let with_rules = self.with_rules();
        let shown = |item: InboxItem| {
            let task = item.ask.task.as_ref().and_then(|t| self.state.tasks.get(t));
            let goal = task.and_then(|t| self.state.goal_of(t));
            let goal = goal.and_then(|id| Some(name(id, self.state.goals.get(id)?)));
            let has = with_rules.contains(&item.ask.project.to_lowercase());
            let rules = has.then(|| item.ask.project.clone());
            Shown { item, goal, rules }
        };
        items.into_iter().map(shown).collect()
    }

    /// `board.goals`, without what the person cleared from the list.
    pub(super) fn goals_board(&self, now: DateTime<Utc>) -> GoalsBoard {
        let mut goals = board(&self.state, &self.goal_presses.held, self.book.get(), now);
        let with_rules = self.with_rules();
        for project in &mut goals.projects {
            project.rules = with_rules.contains(&project.name.to_lowercase());
        }
        goals.without_noted(&self.cleared_notes());
        // With no goal there is nothing of the book to show, so nothing to say it failed for.
        if !self.state.goals.is_empty() {
            goals.decisions_failed = self.book.failure();
        }
        goals
    }

    pub(super) fn goal_page(&self, id: &str, now: DateTime<Utc>) -> Option<GoalPage> {
        let mut page = page(&self.state, id, self.book.get(), now)?;
        page.decisions_failed = self.book.failure();
        page.stages = !self.state.stages_off;
        // A reader knows the coordinator by that name, not by its agent's.
        if let crate::state::Course::Paused { by, .. } = &mut page.course
            && self.state.is_root(by)
        {
            *by = "coordinator".into();
        }
        let dir = self.machine_dir.as_deref();
        page.rules = dir.is_some_and(|d| rules::connected(d, &page.project).is_some());
        Some(page)
    }
}

/// When the lead was last told of the goal since its words changed, as far as the tells the
/// state still holds say.
fn told_at(state: &State, id: &str, g: &Goal) -> Option<DateTime<Utc>> {
    let lead = state.current(g.answers().lead()?);
    let named =
        |m: &crate::state::Msg| m.reference == id || m.text.split_whitespace().any(|w| w == id);
    (state.mail.values())
        .filter(|m| state.current(&m.msg.to) == lead && named(&m.msg))
        .map(|m| m.msg.since)
        .filter(|since| *since >= g.words.at)
        .max()
}

#[derive(Serialize)]
pub(super) struct History {
    text: String,
    versions: Vec<HistoryVersion>,
}

#[derive(Serialize)]
struct HistoryVersion {
    version: u32,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    known: Option<String>,
    how: &'static str,
    by: String,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    done: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<Diff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    again: Option<Diff>,
}

impl Hub {
    /// The text and `known` of each version of `g`, the first first, from the events that made
    /// them.
    pub(in crate::hub) fn goal_words(
        &self,
        g: &Goal,
    ) -> Result<Vec<(String, Option<String>)>, Reject> {
        let mut all: Vec<(String, Option<String>)> = Vec::new();
        for v in &g.versions {
            let lost = |why: &str| Reject::Internal(format!("{}: {why}", v.from));
            let e = self
                .store
                .event(&v.from)
                .map_err(|e| lost(&e.to_string()))?;
            let (text, known) = match e.map(|e| e.body) {
                Some(Body::Known(Known::GoalCreated(d))) => (Some(d.text), d.known),
                Some(Body::Known(Known::GoalChanged(d))) => (d.text, d.known),
                Some(Body::Known(Known::GoalChangeProposed(d))) => (d.text, d.known),
                _ => return Err(lost("holds no words of a goal")),
            };
            let (was, had) = all.last().cloned().unwrap_or_default();
            let known = match known {
                Some(k) => Some(k).filter(|k| !k.trim().is_empty()),
                None => had,
            };
            all.push((text.unwrap_or(was), known));
        }
        Ok(all)
    }

    fn goal_history(&self, id: &str) -> Result<Option<History>, Reject> {
        let Some(g) = self.state.goals.get(id) else {
            return Ok(None);
        };
        let words = self.goal_words(g)?;
        let finished: Vec<DateTime<Utc>> = (self.state.tasks.values())
            .filter(|t| self.state.goal_of(t) == Some(id) && t.state() == TaskState::Completed)
            .map(|t| t.since)
            .collect();
        let change = |was: &(String, Option<String>), now: &(String, Option<String>)| Diff {
            text: (was.0 != now.0).then(|| compare(&was.0, &now.0)),
            known: (was.1 != now.1).then(|| {
                compare(
                    was.1.as_deref().unwrap_or(""),
                    now.1.as_deref().unwrap_or(""),
                )
            }),
        };
        let current = (g.words.text.clone(), g.words.known.clone());
        let mut versions = Vec::new();
        for (i, (v, w)) in g.versions.iter().zip(&words).enumerate().rev() {
            let next = g.versions.get(i + 1).map(|n| n.at);
            let done = finished
                .iter()
                .filter(|at| **at >= v.at && next.is_none_or(|n| **at < n))
                .count();
            versions.push(HistoryVersion {
                version: i as u32 + 1,
                text: w.0.clone(),
                known: w.1.clone(),
                how: if i == 0 { "written" } else { "changed" },
                by: who(&v.by),
                at: v.at,
                accepted: v.accepted,
                why: v.why.clone(),
                done,
                diff: i.checked_sub(1).map(|p| change(&words[p], w)),
                again: (*w != current).then(|| change(&current, w)),
            });
        }
        Ok(Some(History {
            text: g.words.text.clone(),
            versions,
        }))
    }
}

#[derive(Serialize)]
pub(super) struct NoGoal {
    tasks: Vec<PageTask>,
    goals: Vec<Choice>,
}

#[derive(Serialize)]
struct Choice {
    id: String,
    text: String,
    project: String,
}

/// The open work of `project` that is under no goal, and the goals it can be put under.
fn no_goal(state: &State, project: &str) -> NoGoal {
    let mut tasks: Vec<PageTask> = (state.tasks.iter())
        .filter(|(_, t)| t.project == project && !t.state().is_terminal())
        .filter(|(_, t)| state.goal_of(t).is_none())
        .filter_map(|(id, t)| Some(page_task(state, id, t, state.task_row(id, t)?, false)))
        .collect();
    sort_tasks(&mut tasks);
    let goals = (state.goals.iter())
        .filter(|(_, g)| !g.phase().ended())
        .map(|(id, g)| Choice {
            id: id.clone(),
            text: g.words.text.clone(),
            project: g.project.clone(),
        })
        .collect();
    NoGoal { tasks, goals }
}

#[derive(Serialize)]
pub(super) struct Reached {
    goals: Vec<Ended>,
}

#[derive(Serialize)]
struct Ended {
    id: String,
    text: String,
    outcome: &'static str,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<PageEnded>,
}

/// The ended goals of `project`, the latest first. An ended goal keeps no lead.
fn reached(state: &State, project: &str) -> Reached {
    let mut goals: Vec<Ended> = (state.goals.iter())
        .filter(|(_, g)| g.project == project)
        .filter_map(|(id, g)| {
            let (outcome, at) = match g.phase() {
                GoalPhase::Reached { at, .. } => ("reached", *at),
                GoalPhase::Dropped { at, .. } => ("dropped", *at),
                _ => return None,
            };
            Some(Ended {
                id: id.clone(),
                text: g.words.text.clone(),
                outcome,
                at,
                ended: ended_by(g),
            })
        })
        .collect();
    goals.sort_by(|a, b| (b.at, &a.id).cmp(&(a.at, &b.id)));
    Reached { goals }
}

#[derive(Deserialize)]
pub(super) struct ProjectQuery {
    project: String,
}

/// `GET /board/goals/history?id=`.
pub(super) async fn get_history(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<GoalQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let history = hub.lock().unwrap().goal_history(&q.id);
    match history {
        Ok(Some(history)) => axum::Json(history).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, &format!("no goal {}", q.id)),
        Err(r) => reject(r),
    }
}

/// `GET /board/goals/none?project=`.
pub(super) async fn get_no_goal(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<ProjectQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let out = no_goal(&hub.lock().unwrap().state, &q.project);
    axum::Json(out).into_response()
}

/// `GET /board/goals/reached?project=`.
pub(super) async fn get_reached(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<ProjectQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let out = reached(&hub.lock().unwrap().state, &q.project);
    axum::Json(out).into_response()
}

#[cfg(test)]
pub(in crate::hub) mod tests;
