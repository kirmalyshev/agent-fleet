//! What the fleet did for the person, by kind (#2725): tasks finished, questions agents settled,
//! changes sent back, hung commands ended, handovers, agents closed, folders cleaned up, goals and
//! the person's decisions. `Kinds` keeps what those need of the log; [`Tally::kinds`] counts one
//! period. `setup`'s own test of the fleet is work of nobody and is in none of them.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use super::Tally;
use crate::event::{
    ActorKind, BOARD_ACTOR, Event, Known, MsgSent, RetireOutcome, TaskState, TaskStateChanged,
};
use crate::saved::{Saved, What};
use crate::state::decisions::{Book, Entry, Kind, Standing, Whose};
use crate::state::{BOARD_TASK, GoalPhase, PASSES, SETUP_TEST_CHAT, State};

/// How long after it was seen hung an ended command still counts as that one.
const HUNG_FOR: Duration = Duration::days(1);
/// How long before the host says an agent is closed its folder may have gone.
const FOLDER_BEFORE: Duration = Duration::minutes(1);

/// When, and whose command it was.
type Seen = (DateTime<Utc>, Option<String>);

/// A question, to the person or to an agent.
#[derive(Debug, Default, Clone)]
pub(super) struct Ask {
    pub(super) by: String,
    pub(super) project: String,
    /// The tasks it is about: the one it was raised on and the one its reference names.
    tasks: BTreeSet<String>,
    passes: Vec<String>,
    pub(super) to_agent: bool,
    pub(super) rule: Option<String>,
    /// Of `setup`'s test: asked by its agent, or on its task.
    pub(super) test: bool,
    /// The first answer, where an agent gave it.
    pub(super) settled: Option<Settled>,
    answered: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Settled {
    pub(super) at: DateTime<Utc>,
    pub(super) by: String,
    /// The id of its `ask.answered`, which holds the words.
    pub(super) answer: String,
}

/// What an agent told at the end of its work.
#[derive(Debug, Clone)]
pub(super) struct Tell {
    pub(super) at: DateTime<Utc>,
    pub(super) id: String,
    pub(super) reference: String,
    /// A `REPORT`, else a `DONE`.
    pub(super) is_report: bool,
}

/// A closed agent's folder that went.
#[derive(Debug, Clone)]
pub(super) struct Cleaned {
    pub(super) at: DateTime<Utc>,
    pub(super) name: String,
    pub(super) freed: Freed,
}

/// What the retire of a folder said of it.
#[derive(Debug, Default, Clone)]
pub(super) struct Freed {
    pub(super) repo: Option<String>,
    /// Absent where nothing measured it, as on a Mac.
    pub(super) bytes: Option<u64>,
}

/// A folder of an agent: a removal counts once, however many agents worked in it.
#[derive(Debug, Default, Clone)]
struct Folder {
    /// Its agent was closed and the folder is still to go.
    waits: Option<Freed>,
    /// It went, and no closed agent was known for it yet.
    gone: Option<DateTime<Utc>>,
}

/// What belongs to `setup`'s test. An agent does so from its `GO` until it is closed: its name may
/// be another's later. So what it does is looked at as it happens, and not by its name afterwards.
#[derive(Debug, Default, Clone)]
struct SetupTest {
    /// The ids of its `TASK`s.
    given: BTreeSet<String>,
    agents: BTreeSet<String>,
    /// The agents asked for since the first test, by the id of their `spawn.requested`.
    spawned: BTreeMap<String, String>,
    tasks: BTreeSet<String>,
    cards: BTreeSet<String>,
    /// The changes its agents called ready.
    prs: BTreeSet<(String, u64)>,
}

impl SetupTest {
    fn has(&self, agent: &str) -> bool {
        self.agents.contains(agent)
    }

    /// Whether a handover's `replaces` means an agent of the test: it is the id of that agent's
    /// spawn, or the agent itself (#640).
    fn is_replaced(&self, replaces: &str) -> bool {
        self.has(self.spawned.get(replaces).map_or(replaces, String::as_str))
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Kinds {
    /// The day of the first event.
    first: Option<NaiveDate>,
    /// When each task was completed; one opened again after its end is not in it.
    pub(super) completed: BTreeMap<String, DateTime<Utc>>,
    pub(super) asks: BTreeMap<String, Ask>,
    /// The tasks each agent was ever given.
    pub(super) held: BTreeMap<String, BTreeSet<String>>,
    /// The newest report of each hung command, by host and pid, with its agent.
    hung: BTreeMap<(String, u32), Seen>,
    /// The hung commands that were ended, each by host, pid and start.
    ended: BTreeMap<(String, u32, DateTime<Utc>), Seen>,
    /// The handoffs asked for and not answered.
    handoffs: BTreeSet<String>,
    handed: Vec<DateTime<Utc>>,
    closed: Vec<DateTime<Utc>>,
    /// The folder each agent was started in, and what became of each, by host and path.
    trees: BTreeMap<String, String>,
    /// The repository each agent was started for.
    repos: BTreeMap<String, String>,
    folders: BTreeMap<(String, String), Folder>,
    pub(super) cleaned: Vec<Cleaned>,
    /// Each agent that had a folder of its own, and whether that ever held work outside the
    /// default branch.
    pub(super) built: BTreeMap<String, bool>,
    /// Those that called a change ready.
    pub(super) readied: BTreeSet<String>,
    /// What each agent told as `REPORT` or `DONE`, in log order.
    pub(super) tells: BTreeMap<String, Vec<Tell>>,
    setup: SetupTest,
}

/// The host in an agent's id.
fn host_of(agent: &str) -> &str {
    let id = agent.strip_prefix("agent:").unwrap_or(agent);
    id.split('/').next().unwrap_or(id)
}

/// The last part of a folder's path.
fn name_of(path: &str) -> String {
    let path = path.trim_end_matches('/');
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// The task a reference names: itself, or that of the issue `<owner>/<repo>#<n>`.
pub(super) fn task_of(reference: &str) -> Option<String> {
    if reference.starts_with("task:") {
        return Some(reference.to_string());
    }
    let (repo, n) = reference.split_once('#')?;
    Some(crate::state::task_id(repo, n.parse().ok()?))
}

/// Whether `e` hands in `setup`'s test: its chat's id says so.
fn is_setup_test(e: &Event) -> bool {
    e.actor.kind == ActorKind::Agent
        && e.actor
            .id
            .rsplit_once("/chat/")
            .is_some_and(|(_, id)| id.starts_with(SETUP_TEST_CHAT))
}

impl Kinds {
    pub(super) fn add(&mut self, e: &Event, k: &Known) {
        self.first.get_or_insert(e.ts.date_naive());
        match k {
            Known::MsgSent(m) => {
                self.told(e, m);
                if m.kind.eq_ignore_ascii_case("READY")
                    && self.setup.has(&e.actor.id)
                    && let Some((repo, n)) = crate::state::pr::pr_of(&m.reference, &m.text)
                {
                    self.setup.prs.insert((repo.to_ascii_lowercase(), n));
                }
                if m.kind == BOARD_TASK && is_setup_test(e) {
                    self.setup.given.insert(e.id.clone());
                } else if self.setup.given.contains(&m.reference) {
                    if m.to == BOARD_ACTOR {
                        // Its report is the id of the card it ended in, and nothing else.
                        self.setup.cards.insert(m.text.trim().to_string());
                    } else if m.kind == PASSES && self.setup.spawned.values().any(|a| *a == m.to) {
                        let held = self.held.get(&m.to).into_iter().flatten();
                        self.setup.tasks.extend(held.cloned());
                        self.setup.agents.insert(m.to.clone());
                    }
                }
            }
            Known::TaskState(d) if d.said_later().is_some() => {}
            Known::TaskState(TaskStateChanged { state, .. }) => {
                let Some(task) = &e.task else { return };
                if *state == TaskState::Completed {
                    self.completed.insert(task.clone(), e.ts);
                } else {
                    self.completed.remove(task);
                }
            }
            Known::TaskAssigned(a) => {
                if let Some(task) = &e.task {
                    let held = self.held.entry(a.agent.clone()).or_default();
                    held.insert(task.clone());
                    if self.setup.has(&a.agent) {
                        self.setup.tasks.insert(task.clone());
                    }
                }
            }
            Known::AskRaised(a) => {
                let named = a.reference.as_deref().and_then(task_of);
                let tasks: BTreeSet<String> = e.task.clone().into_iter().chain(named).collect();
                let to_agent = a.addressee.is_some();
                let test = self.setup.has(&e.actor.id) || !tasks.is_disjoint(&self.setup.tasks);
                let ask = Ask {
                    by: e.actor.id.clone(),
                    project: e.project.clone(),
                    tasks,
                    passes: a.passes.clone(),
                    to_agent,
                    rule: a.rule.clone(),
                    test,
                    ..Ask::default()
                };
                self.asks.insert(e.id.clone(), ask);
            }
            Known::AskAnswered(_) => {
                let ask = e.re.as_ref().and_then(|re| self.asks.get_mut(re));
                if let Some(ask) = ask.filter(|a| !a.answered) {
                    ask.answered = true;
                    if ask.to_agent && !ask.test && e.actor.kind == ActorKind::Agent {
                        ask.settled = Some(Settled {
                            at: e.ts,
                            by: e.actor.id.clone(),
                            answer: e.id.clone(),
                        });
                    }
                }
            }
            Known::ProcessHung(h) => {
                let key = (h.host.clone(), h.pid);
                self.hung.insert(key, (e.ts, h.agent.clone()));
            }
            Known::ProcessKilled(d) => {
                for p in &d.pids {
                    let key = (d.host.clone(), p.pid);
                    let Some((seen, agent)) = self.hung.get(&key) else {
                        continue;
                    };
                    if agent.as_ref().is_some_and(|a| self.setup.has(a)) {
                        continue;
                    }
                    if e.ts >= *seen && e.ts - *seen < HUNG_FOR {
                        self.ended
                            .entry((key.0, key.1, p.started))
                            .or_insert_with(|| (e.ts, agent.clone()));
                    }
                }
            }
            Known::SpawnRequested(d) => {
                self.repos.insert(d.agent.clone(), d.repo.clone());
                let of_test = match &d.replaces {
                    // The test goes on with the new one, and is no handover of anybody's work.
                    Some(old) if self.setup.is_replaced(old) => {
                        self.setup.agents.insert(d.agent.clone());
                        true
                    }
                    Some(_) => {
                        self.handoffs.insert(e.id.clone());
                        false
                    }
                    None => !self.setup.given.is_empty(),
                };
                if of_test {
                    self.setup.spawned.insert(e.id.clone(), d.agent.clone());
                }
            }
            Known::SpawnResult(d) if d.ok => {
                if e.re.as_ref().is_some_and(|re| self.handoffs.remove(re)) {
                    self.handed.push(e.ts);
                }
                if let Some(tree) = &d.worktree {
                    self.trees.insert(d.agent.clone(), tree.clone());
                    // A second start does not take back what it built before.
                    self.built.entry(d.agent.clone()).or_insert(false);
                }
            }
            Known::RetireResult(d)
                if matches!(d.outcome(), RetireOutcome::Retired | RetireOutcome::Stashed) =>
            {
                self.setup.spawned.retain(|_, a| *a != d.agent);
                if self.setup.agents.remove(&d.agent) {
                    self.trees.remove(&d.agent);
                    return;
                }
                self.closed.push(e.ts);
                if let Some(tree) = self.trees.remove(&d.agent) {
                    let freed = Freed {
                        repo: self.repos.get(&d.agent).cloned(),
                        bytes: crate::freed::measured_by_answer(&d.text),
                    };
                    let name = name_of(&tree);
                    let key = (host_of(&d.agent).to_string(), tree);
                    let folder = self.folders.entry(key).or_default();
                    match folder.gone.take() {
                        Some(at) if e.ts - at <= FOLDER_BEFORE => {
                            self.cleaned.push(Cleaned { at, name, freed });
                        }
                        _ => folder.waits = Some(freed),
                    }
                }
            }
            Known::WorktreeState(d) if !d.in_main => {
                let here = |(agent, tree): &(&String, &String)| {
                    **tree == d.path && host_of(agent) == d.host
                };
                for (agent, _) in self.trees.iter().filter(here) {
                    self.built.insert(agent.clone(), true);
                }
            }
            Known::WorktreeGone(d) => {
                let folder = self
                    .folders
                    .entry((d.host.clone(), d.path.clone()))
                    .or_default();
                if let Some(freed) = folder.waits.take() {
                    self.cleaned.push(Cleaned {
                        at: e.ts,
                        name: name_of(&d.path),
                        freed,
                    });
                } else {
                    folder.gone = Some(e.ts);
                }
            }
            _ => {}
        }
    }

    fn told(&mut self, e: &Event, m: &MsgSent) {
        if e.actor.kind != ActorKind::Agent || self.setup.has(&e.actor.id) {
            return;
        }
        let is = |kind: &str| m.kind.eq_ignore_ascii_case(kind);
        if is("READY") && crate::state::pr::pr_of(&m.reference, &m.text).is_some() {
            self.readied.insert(e.actor.id.clone());
        } else if is("REPORT") || is("DONE") {
            let tells = self.tells.entry(e.actor.id.clone()).or_default();
            tells.push(Tell {
                at: e.ts,
                id: e.id.clone(),
                reference: m.reference.clone(),
                is_report: is("REPORT"),
            });
        }
    }

    pub(super) fn is_test_pr(&self, pr: &(String, u64)) -> bool {
        self.setup.prs.contains(pr)
    }

    /// Whether `setup`'s test is what this task, or this card, is of.
    pub(super) fn is_test_task(&self, task: &str) -> bool {
        self.setup.tasks.contains(task)
    }

    pub(super) fn is_test_card(&self, ask: &str) -> bool {
        self.setup.cards.contains(ask) || self.asks.get(ask).is_some_and(|a| a.test)
    }

    /// The tasks that had a card to the person.
    pub(super) fn carded(&self) -> BTreeSet<&str> {
        let mut tasks = BTreeSet::new();
        for (id, ask) in &self.asks {
            if !ask.to_agent && !self.setup.cards.contains(id) {
                self.about(id, &mut BTreeSet::new(), &mut tasks);
            }
        }
        tasks
    }

    pub(super) fn renamed_task(&mut self, from: &str, to: &str) {
        if let Some(at) = self.completed.remove(from) {
            self.completed.insert(to.to_string(), at);
        }
        if self.setup.tasks.remove(from) {
            self.setup.tasks.insert(to.to_string());
        }
        let asked = self.asks.values_mut().map(|a| &mut a.tasks);
        for tasks in asked.chain(self.held.values_mut()) {
            if tasks.remove(from) {
                tasks.insert(to.to_string());
            }
        }
    }

    pub(super) fn renamed_agent(&mut self, from: &str, to: &str) {
        if let Some(tasks) = self.held.remove(from) {
            self.held.entry(to.to_string()).or_default().extend(tasks);
        }
        for of in [&mut self.trees, &mut self.repos] {
            if let Some(it) = of.remove(from) {
                of.insert(to.to_string(), it);
            }
        }
        if let Some(built) = self.built.remove(from) {
            *self.built.entry(to.to_string()).or_default() |= built;
        }
        if self.readied.remove(from) {
            self.readied.insert(to.to_string());
        }
        if let Some(tells) = self.tells.remove(from) {
            self.tells.entry(to.to_string()).or_default().extend(tells);
        }
        if self.setup.agents.remove(from) {
            self.setup.agents.insert(to.to_string());
        }
        for agent in self.setup.spawned.values_mut().filter(|a| *a == from) {
            *agent = to.to_string();
        }
        let hung = self.hung.values_mut().chain(self.ended.values_mut());
        for agent in hung.filter_map(|(_, a)| a.as_mut()).filter(|a| *a == from) {
            *agent = to.to_string();
        }
    }

    /// The tasks of the question `id`, those of the questions it passes on with them.
    fn about<'a>(&'a self, id: &str, seen: &mut BTreeSet<&'a str>, into: &mut BTreeSet<&'a str>) {
        let Some((id, ask)) = self.asks.get_key_value(id) else {
            return;
        };
        if seen.insert(id) {
            into.extend(ask.tasks.iter().map(String::as_str));
            for passed in &ask.passes {
                self.about(passed, seen, into);
            }
        }
    }
}

/// How many, and how many of them are counted with no task that is counted: what else an agent did
/// on a task finished without a card is part of that task.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Apart {
    pub all: u64,
    pub apart: u64,
}

impl Apart {
    fn add(&mut self, on_counted: bool) {
        self.all += 1;
        self.apart += u64::from(!on_counted);
    }
}

/// The person's answers that `Book` calls a decision of theirs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decided {
    /// On a card of a product choice.
    pub product: u64,
    /// On a card whose rule is none of the listed names, or that has none: of what kind it was
    /// nobody can say.
    pub unnamed: u64,
}

/// What the fleet did in one period.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Period {
    /// The last days, today counted; absent: the whole log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u64>,
    /// Tasks whose newest state is completed, and those that never had a card for the person.
    pub tasks: u64,
    pub without_card: u64,
    /// Questions one agent asked and another settled.
    pub settled: Apart,
    /// Merged changes that a reviewer sent back before the merge, each once.
    pub sent_back: Apart,
    pub hung: Apart,
    pub handed: u64,
    pub closed: u64,
    pub folders: u64,
    pub goals_reached: u64,
    /// Absent while the hub has not read its decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions: Option<Decided>,
    /// The time of the person this saved, from the first day it can be counted; absent under one
    /// minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<Saved>,
    /// What the models wrote; absent where nothing is counted, and from a hub from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Changes merged and questions to the person, `setup`'s own test left out. Absent from a hub from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<u64>,
}

impl Period {
    /// How many of a kind the time saved counts: nothing twice.
    fn counted(&self, what: What) -> u64 {
        match what {
            What::Task => self.without_card,
            What::Question => self.settled.apart,
            What::SentBack => self.sent_back.apart,
            What::Hung => self.hung.apart,
            What::Other => 0,
        }
    }
}

/// Before this day a card mostly named the task of the agent that raised it, not the one it was
/// about, so tasks look as if they had none. It is the day this program changed: a fleet that
/// updated later has a few days counted too many.
fn cards_named_from() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 23).expect("a day of the calendar")
}

/// The first day the log holds each kind; absent where it has none.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct KindsSince {
    /// Of anything at all. Absent from a hub from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<NaiveDate>,
    pub tasks: Option<NaiveDate>,
    /// The first day from which a task without a card can be told from one with.
    pub cards: Option<NaiveDate>,
    pub settled: Option<NaiveDate>,
    pub sent_back: Option<NaiveDate>,
    pub hung: Option<NaiveDate>,
    pub handed: Option<NaiveDate>,
    pub closed: Option<NaiveDate>,
    pub folders: Option<NaiveDate>,
    pub decisions: Option<NaiveDate>,
    /// The state keeps the last days of them only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<NaiveDate>,
}

impl KindsSince {
    pub fn days(&self) -> [(&'static str, Option<NaiveDate>); 9] {
        [
            ("tasks finished", self.tasks),
            ("cards that name a task", self.cards),
            ("questions agents settled", self.settled),
            ("changes sent back", self.sent_back),
            ("hung commands ended", self.hung),
            ("handovers", self.handed),
            ("agents closed", self.closed),
            ("folders cleaned up", self.folders),
            ("decisions with a rule", self.decisions),
        ]
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub since: KindsSince,
    /// Open now.
    pub goals_open: u64,
    /// 7 days, 30 days and the whole log.
    pub periods: Vec<Period>,
}

/// The periods every number is given for.
pub const PERIODS: [Option<u64>; 3] = [Some(7), Some(30), None];

/// What the report needs of the state and the decisions, taken while they are held: the counting
/// itself is done without them.
#[derive(Debug, Default, Clone)]
pub struct Held {
    goals_open: u64,
    reached: Vec<DateTime<Utc>>,
    /// The person's decisions that stand: when, and on which card.
    decisions: Option<Vec<(DateTime<Utc>, String)>>,
    /// What the models wrote, by day.
    tokens: BTreeMap<NaiveDate, u64>,
}

/// The person's own answers that the book calls a decision and that stand.
pub(super) fn decided(book: &Book) -> impl Iterator<Item = &Entry> {
    book.entries.values().filter(|e| {
        e.kind != Kind::Note
            && e.whose() != Whose::Agent
            && e.standing == Standing::Stands
            && e.mark.is_decision()
    })
}

impl Held {
    pub fn of(state: &State, book: Option<&Book>) -> Self {
        let mut held = Self::default();
        for goal in state.goals.values() {
            match goal.phase() {
                GoalPhase::Open | GoalPhase::Closing(_) => held.goals_open += 1,
                GoalPhase::Reached { at, .. } => held.reached.push(*at),
                GoalPhase::Proposed | GoalPhase::Dropped { .. } => {}
            }
        }
        for (day, entries) in &state.tokens.days {
            let models = entries.iter().flat_map(|e| &e.models);
            held.tokens
                .insert(*day, models.filter_map(|m| m.output).sum());
        }
        held.decisions = book.map(|b| {
            decided(b)
                .filter_map(|e| Some((e.at, e.ask.clone()?)))
                .collect()
        });
        held
    }
}

impl Tally {
    pub fn kinds(&self, held: &Held, now: DateTime<Utc>) -> Report {
        let k = &self.kinds;
        let carded = k.carded();
        let mut about: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for (id, _) in k.asks.iter().filter(|(_, a)| a.settled.is_some()) {
            k.about(id, &mut BTreeSet::new(), about.entry(id).or_default());
        }
        let sent_back = || {
            let of = |(key, _): &(&(String, u64), &super::Pr)| !k.is_test_pr(key);
            let back = self.prs.iter().filter(|(_, p)| p.sent_back).filter(of);
            back.map(|(_, p)| p)
        };
        let day = |at: &DateTime<Utc>| at.date_naive();
        let first = |days: &mut dyn Iterator<Item = NaiveDate>| days.min();
        let period = |days: Option<u64>, from: Option<NaiveDate>| {
            let within = |at: &DateTime<Utc>| from.is_none_or(|from| day(at) >= from);
            let count = |list: &[DateTime<Utc>]| list.iter().filter(|at| within(at)).count() as u64;
            let finished = || {
                (k.completed.iter())
                    .filter(|(task, at)| within(at) && !k.setup.tasks.contains(*task))
                    .map(|(task, _)| task.as_str())
            };
            let counted: BTreeSet<&str> = finished().filter(|t| !carded.contains(t)).collect();
            let on_counted = |agent: Option<&str>| {
                let tasks = agent.and_then(|a| k.held.get(a));
                tasks.is_some_and(|t| t.iter().any(|t| counted.contains(t.as_str())))
            };
            let mut p = Period {
                days,
                tasks: finished().count() as u64,
                without_card: counted.len() as u64,
                handed: count(&k.handed),
                closed: count(&k.closed),
                folders: k.cleaned.iter().filter(|c| within(&c.at)).count() as u64,
                goals_reached: count(&held.reached),
                ..Period::default()
            };
            for (id, tasks) in &about {
                if k.asks[*id].settled.as_ref().is_some_and(|s| within(&s.at)) {
                    p.settled.add(!tasks.is_disjoint(&counted));
                }
            }
            for pr in sent_back() {
                if pr.merged.as_ref().is_some_and(within) {
                    p.sent_back.add(on_counted(pr.worker.as_deref()));
                }
            }
            for (_, agent) in k.ended.values().filter(|(at, _)| within(at)) {
                p.hung.add(on_counted(agent.as_deref()));
            }
            let written = held
                .tokens
                .iter()
                .filter(|(d, _)| from.is_none_or(|f| **d >= f));
            p.tokens = Some(written.map(|(_, n)| n).sum()).filter(|n| *n > 0);
            let own = self.prs.iter().filter(|(key, _)| !k.is_test_pr(key));
            let merged = own.filter_map(|(_, p)| p.merged).filter(|at| within(at));
            p.merged = Some(merged.count() as u64);
            let cards = self.cards.iter().filter(|c| !k.is_test_card(&c.id));
            p.asked = Some(cards.filter(|c| within(&c.at)).count() as u64);
            p.decisions = held.decisions.as_ref().map(|all| {
                let mut d = Decided::default();
                for (_, ask) in all.iter().filter(|(at, _)| within(at)) {
                    if k.is_test_card(ask) {
                        continue;
                    }
                    let rule = k.asks.get(ask).and_then(|a| a.rule.as_deref());
                    match rule.filter(|r| crate::decide::says_what(r)) {
                        Some(rule) => {
                            d.product += u64::from(crate::decide::is_product_choice(rule))
                        }
                        None => d.unnamed += 1,
                    }
                }
                d
            });
            p
        };
        let whole = |days: Option<u64>| {
            let from = days.and_then(|n| {
                now.date_naive()
                    .checked_sub_days(chrono::Days::new(n.max(1) - 1))
            });
            let mut p = period(days, from);
            // A log that begins later is whole: nothing is left out of it, so nothing is said.
            let first_day = crate::saved::first_day();
            let early = from.max(k.first).is_some_and(|d| d < first_day);
            p.saved = if early {
                let counted = period(days, Some(first_day));
                Saved::of(|w| counted.counted(w), Some(first_day))
            } else {
                Saved::of(|w| p.counted(w), None)
            };
            p
        };
        Report {
            goals_open: held.goals_open,
            since: KindsSince {
                log: k.first,
                tokens: held.tokens.keys().next().copied(),
                tasks: first(&mut k.completed.values().map(day)),
                cards: k.first.map(|day| day.max(cards_named_from())),
                settled: first(
                    &mut k
                        .asks
                        .values()
                        .filter_map(|a| a.settled.as_ref().map(|s| day(&s.at))),
                ),
                sent_back: first(&mut sent_back().filter_map(|p| p.merged.as_ref().map(day))),
                hung: first(&mut k.ended.values().map(|(at, _)| day(at))),
                handed: first(&mut k.handed.iter().map(day)),
                closed: first(&mut k.closed.iter().map(day)),
                folders: first(&mut k.cleaned.iter().map(|c| day(&c.at))),
                decisions: (held.decisions.iter().flatten())
                    .filter(|(_, ask)| k.asks.get(ask).is_some_and(|a| a.rule.is_some()))
                    .map(|(at, _)| day(at))
                    .min(),
            },
            periods: PERIODS.into_iter().map(whole).collect(),
        }
    }
}

/// The rows of `stats --did`, one number for each period.
pub fn rows(r: &Report, out: &mut String) {
    let mut row = |label: &str, of: &dyn Fn(&Period) -> String| {
        out.push_str(&format!("{label:<28}"));
        for p in &r.periods {
            out.push_str(&format!("{:>10}", of(p)));
        }
        out.push('\n');
    };
    let named = |days: Option<u64>| days.map_or("all time".into(), |n| format!("{n} days"));
    let mut saved = String::new();
    for p in &r.periods {
        if let Some(s) = &p.saved {
            saved.push_str(&format!("  {:<10}about {}\n", named(p.days), s.beside()));
        }
    }
    row("tasks finished", &|p| p.tasks.to_string());
    row("  without a card for you", &|p| p.without_card.to_string());
    // "apart": on no task of the row above, so that nothing is counted twice.
    let mut apart = |label: &str, of: fn(&Period) -> Apart| {
        row(label, &|p| of(p).all.to_string());
        row("  apart from those tasks", &|p| of(p).apart.to_string());
    };
    apart("questions agents settled", |p| p.settled);
    apart("changes sent back, merged", |p| p.sent_back);
    apart("hung commands ended", |p| p.hung);
    row("handovers", &|p| p.handed.to_string());
    row("agents closed", &|p| p.closed.to_string());
    row("folders cleaned up", &|p| p.folders.to_string());
    row("goals reached", &|p| p.goals_reached.to_string());
    if r.periods.iter().any(|p| p.decisions.is_some()) {
        let of = |p: &Period| p.decisions.unwrap_or_default();
        row("your product decisions", &|p| of(p).product.to_string());
        row("  answers of no listed rule", &|p| {
            of(p).unnamed.to_string()
        });
    }
    out.push_str(&format!("goals open now: {}\n", r.goals_open));
    if !saved.is_empty() {
        out.push_str("time saved, our estimate and not measured:\n");
        out.push_str(&saved);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::{Value, json};

    use super::*;

    pub const LEAD: &str = "agent:h/s/lead";
    pub const W: &str = "agent:h/s/worker";
    pub const X: &str = "agent:h/s/other";
    pub const ME: &str = "human:board";

    /// A log: each event one minute after the one before, `at` days into March.
    pub(in crate::did) struct Log {
        pub day: u32,
        pub events: Vec<Event>,
    }

    impl Log {
        pub fn new() -> Self {
            let mut log = Self {
                day: 10,
                events: Vec::new(),
            };
            let role = json!({"agent": LEAD, "level": "domain-lead"});
            log.add("host:h", "agent.role", role);
            log
        }

        /// The new event's id. `on` is `task` or `re`.
        pub fn with(&mut self, by: &str, ty: &str, data: Value, on: &[(&str, &str)]) -> String {
            let n = self.events.len();
            let id = format!("01J{n:023}");
            let mut v = json!({
                "id": id, "v": 1, "type": ty, "data": data, "project": "p",
                "ts": format!("2026-03-{:02}T{:02}:{:02}:00Z", self.day, 10 + n / 60, n % 60),
                "actor": {"kind": by.split(':').next().unwrap(), "id": by},
            });
            for (k, to) in on {
                v[*k] = (*to).into();
            }
            let e: Event = serde_json::from_value(v).unwrap();
            assert!(matches!(e.body, crate::event::Body::Known(_)), "{e:?}");
            self.events.push(e);
            id
        }

        pub fn add(&mut self, by: &str, ty: &str, data: Value) -> String {
            self.with(by, ty, data, &[])
        }

        pub fn give(&mut self, agent: &str, task: &str) {
            let on = [("task", task)];
            self.with(LEAD, "task.created", json!({"title": "t"}), &on);
            self.with(LEAD, "task.assigned", json!({"agent": agent}), &on);
        }

        pub fn task(&mut self, task: &str, state: &str) {
            let on = [("task", task)];
            self.with(LEAD, "task.state", json!({"state": state}), &on);
        }

        /// `by` asks the lead on `task`, and the lead settles it.
        pub fn settled(&mut self, by: &str, task: &str) {
            let ask = json!({"question": "?", "options": [], "addressee": LEAD});
            let id = self.with(by, "ask.raised", ask, &[("task", task)]);
            let answer = json!({"answer": "yes", "msg": "01J"});
            for _ in 0..2 {
                self.with(LEAD, "ask.answered", answer.clone(), &[("re", &id)]);
            }
        }

        /// `by`'s change is sent back `times` and merged.
        pub fn sent_back(&mut self, by: &str, pr: u64, times: usize) {
            let tell = |to: &str, kind: &str| json!({"to": to, "kind": kind, "ref": format!("o/r#{pr}"), "text": "x"});
            self.add(by, "msg.sent", tell(LEAD, "READY"));
            for _ in 0..times {
                self.add(LEAD, "msg.sent", tell(by, "CHANGES"));
            }
            self.merged(pr);
        }

        pub fn merged(&mut self, pr: u64) {
            let done = json!({"repo": "o/r", "pr": pr, "sha": "a".repeat(40), "commit": "c"});
            self.add(LEAD, "merge.done", done);
        }

        pub fn hung(&mut self, agent: &str, pid: u32) {
            let hung = json!({"host": "h", "pid": pid, "agent": agent});
            self.add("host:h", "proc.hung", hung.clone());
            self.add("host:h", "proc.hung", hung);
            let pids = json!([{"pid": pid, "started": "2026-03-01T00:00:00Z"}]);
            for _ in 0..2 {
                self.add(agent, "proc.killed", json!({"host": "h", "pids": pids}));
            }
        }

        pub fn report(&self) -> Report {
            let mut tally = Tally::default();
            for e in &self.events {
                tally.add(e);
            }
            let (state, book) = Book::fold(&self.events);
            let held = Held::of(&state, Some(&book));
            tally.kinds(&held, "2026-03-12T12:00:00Z".parse().unwrap())
        }

        pub fn week(&self) -> Period {
            self.report().periods[0].clone()
        }
    }

    /// A question, a sent back change and a hung command of an agent whose task counts are part
    /// of that task; the same beside it are not. Each is one, however often it was said.
    #[test]
    fn what_belongs_to_a_counted_task_is_not_counted_twice() {
        let mut log = Log::new();
        log.give(W, "task:r/1");
        log.settled(W, "task:r/1");
        log.sent_back(W, 7, 2);
        log.hung(W, 70);
        log.task("task:r/1", "completed");
        // Its task is still open, so nothing of it is counted yet.
        log.give(X, "task:r/2");
        log.settled(X, "task:r/2");
        log.sent_back(X, 8, 1);
        log.hung(X, 80);
        let p = log.week();
        assert_eq!((p.tasks, p.without_card), (1, 1));
        let two = Apart { all: 2, apart: 1 };
        assert_eq!((p.settled, p.sent_back, p.hung), (two, two, two));

        // A card for the person on the first task, named by its issue: it no longer counts, so
        // the three on it stand by themselves.
        let card = json!({"question": "?", "options": [], "reference": "o/r#1"});
        log.add(LEAD, "ask.raised", card);
        let p = log.week();
        assert_eq!((p.tasks, p.without_card), (1, 0));
        let two = Apart { all: 2, apart: 2 };
        assert_eq!((p.settled, p.sent_back, p.hung), (two, two, two));
    }

    #[test]
    fn a_card_that_passes_a_question_on_is_a_card_of_its_task() {
        let mut log = Log::new();
        log.give(W, "task:r/1");
        let ask = json!({"question": "?", "options": [], "addressee": LEAD});
        let asked = log.with(W, "ask.raised", ask, &[("task", "task:r/1")]);
        let card = json!({"question": "?", "options": [], "passes": [asked]});
        log.add(LEAD, "ask.raised", card);
        log.task("task:r/1", "completed");
        let p = log.week();
        assert_eq!((p.tasks, p.without_card), (1, 0));
    }

    #[test]
    fn a_task_opened_again_is_not_finished_and_a_renamed_one_is_one() {
        let mut log = Log::new();
        log.give(W, "task:r/1");
        log.task("task:r/1", "completed");
        assert_eq!(log.week().tasks, 1);
        log.with(
            LEAD,
            "task.renamed",
            json!({"to": "task:r/9"}),
            &[("task", "task:r/1")],
        );
        assert_eq!(log.week().tasks, 1);
        log.task("task:r/9", "working");
        assert_eq!(log.week().tasks, 0);
    }

    /// One definition for the row of `stats --did` and the page's square: a `CHANGES` whose
    /// reference is the change, before its merge.
    #[test]
    fn a_changes_on_a_plan_or_after_the_merge_sends_nothing_back() {
        let mut log = Log::new();
        let changes = |reference: &str| json!({"to": W, "kind": "CHANGES", "ref": reference, "text": "as in o/r#7"});
        log.add(LEAD, "msg.sent", changes("the plan"));
        log.merged(7);
        log.merged(8);
        log.add(LEAD, "msg.sent", changes("o/r#8"));
        assert_eq!(log.week().sent_back.all, 0);
        // Sent back and never merged is no merged change.
        log.add(LEAD, "msg.sent", changes("o/r#9"));
        assert_eq!(log.week().sent_back.all, 0);
    }

    #[test]
    fn only_a_command_seen_hung_the_day_before_counts_as_ended() {
        let mut log = Log::new();
        let kill = |pid: u32| json!({"host": "h", "pids": [{"pid": pid, "started": "2026-03-01T00:00:00Z"}]});
        log.add(W, "proc.killed", kill(5));
        log.add("host:h", "proc.hung", json!({"host": "h", "pid": 6}));
        log.day = 12;
        log.add(W, "proc.killed", kill(6));
        assert_eq!(log.week().hung.all, 0);
    }

    /// A folder is one, whoever worked in it and whichever event came first.
    #[test]
    fn a_handover_an_agent_closed_and_its_folder_count_once() {
        let mut log = Log::new();
        let spawn = |agent: &str, replaces: Option<&str>| {
            let mut v = json!({"name": "n", "agent": agent, "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "b", "why": "w"});
            if let Some(r) = replaces {
                v["replaces"] = r.into();
            }
            v
        };
        let up = |agent: &str| json!({"agent": agent, "ok": true, "worktree": "/w/a"});
        let closed = |agent: &str, outcome: &str| json!({"agent": agent, "ok": true, "outcome": outcome, "text": ""});
        let gone = json!({"host": "h", "path": "/w/a"});
        let first = log.add(LEAD, "spawn.requested", spawn(W, None));
        log.with("host:h", "spawn.result", up(W), &[("re", &first)]);
        let next = log.add(LEAD, "spawn.requested", spawn(X, Some(W)));
        log.with("host:h", "spawn.result", up(X), &[("re", &next)]);
        log.add("host:h", "retire.result", closed(W, "retired"));
        log.add("host:h", "retire.result", closed(X, "kept"));
        let p = log.week();
        assert_eq!((p.handed, p.closed, p.folders), (1, 1, 0));
        // The folder goes just before the host says so.
        log.add("host:h", "worktree.gone", gone.clone());
        log.add("host:h", "retire.result", closed(X, "retired"));
        let p = log.week();
        assert_eq!((p.handed, p.closed, p.folders), (1, 2, 1));
        // One nobody worked in is nobody's.
        log.add(
            "host:h",
            "worktree.gone",
            json!({"host": "h", "path": "/w/b"}),
        );
        assert_eq!(log.week().folders, 1);
    }

    #[test]
    fn decisions_are_the_books_and_only_a_product_choice_counts() {
        let mut log = Log::new();
        let card = |log: &mut Log, rule: Option<&str>| {
            let mut v = json!({"question": "?", "options": []});
            if let Some(rule) = rule {
                v["rule"] = rule.into();
                v["why"] = "w".into();
            }
            log.with(LEAD, "ask.raised", v, &[("task", "task:r/1")])
        };
        let answer = json!({"answer": "yes", "msg": "01J"});
        let mut answered = Vec::new();
        for rule in [
            Some("product choice"),
            Some("Product choice"),
            Some("money"),
            Some("how it looks"),
            None,
            // The program's own name says what it is about; "other" does not.
            Some("only a person can clear it"),
            Some("other"),
        ] {
            let id = card(&mut log, rule);
            answered.push(log.with(ME, "ask.answered", answer.clone(), &[("re", &id)]));
        }
        // Said in a chat and written down by the agent.
        let id = card(&mut log, Some("product choice"));
        let said = json!({"reason": "answered in chat", "answer": "yes"});
        log.with(LEAD, "ask.withdrawn", said, &[("re", &id)]);
        let of = |product, unnamed| Some(Decided { product, unnamed });
        assert_eq!(log.week().decisions, of(3, 3));
        // Only a comment, as the book has it.
        let mark = json!({"decision": false});
        log.with(ME, "answer.marked", mark, &[("re", &answered[0])]);
        assert_eq!(log.week().decisions, of(2, 3));
    }

    /// The hub that has not read its decisions says none, and never 0.
    #[test]
    fn without_the_book_there_is_no_number_of_decisions() {
        let held = Held::of(&State::default(), None);
        let r = Tally::default().kinds(&held, Utc::now());
        assert!(r.periods.iter().all(|p| p.decisions.is_none()));
        let mut out = String::new();
        rows(&r, &mut out);
        assert!(!out.contains("decisions"), "{out}");
    }

    #[test]
    fn setups_own_test_is_no_work() {
        // A handover names the agent it replaces, or the spawn of that agent (#640).
        for by_spawn in [false, true] {
            setups_test(by_spawn);
        }
    }

    fn setups_test(by_spawn: bool) {
        let mut log = Log::new();
        let root = "agent:h/s/coordinator";
        let chat = format!("agent:h/chat/{SETUP_TEST_CHAT}01ab");
        let role = json!({"agent": root, "level": "root-coordinator"});
        log.add("host:h", "agent.role", role);
        let task = json!({"to": root, "kind": "TASK", "ref": "chat:1", "text": "Read"});
        let test = log.add(&chat, "msg.sent", task);
        let spawn = |log: &mut Log, agent: &str, replaces: Option<&str>| {
            let mut v = json!({"name": "n", "agent": agent, "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "b", "why": "w"});
            if let Some(r) = replaces {
                v["replaces"] = r.into();
            }
            let asked = log.add(root, "spawn.requested", v);
            let up = json!({"agent": agent, "ok": true, "worktree": "/w/a"});
            log.with("host:h", "spawn.result", up, &[("re", &asked)]);
            asked
        };
        let closed = |log: &mut Log, agent: &str| {
            let v = json!({"agent": agent, "ok": true, "outcome": "retired", "text": ""});
            log.add("host:h", "retire.result", v);
        };
        let first = spawn(&mut log, W, None);
        log.give(W, "task:r/n");
        log.add(
            root,
            "msg.sent",
            json!({"to": W, "kind": "GO", "ref": test, "text": "go"}),
        );
        // All that an agent can do: it asks and is answered, has a hung command ended, has a
        // change sent back, and is handed on; the next one does the same.
        log.settled(W, "task:r/n");
        log.hung(W, 70);
        log.sent_back(W, 7, 1);
        spawn(&mut log, X, Some(if by_spawn { &first } else { W }));
        closed(&mut log, W);
        log.with(
            root,
            "task.assigned",
            json!({"agent": X}),
            &[("task", "task:r/n")],
        );
        log.settled(X, "task:r/n");
        log.hung(X, 80);
        log.sent_back(X, 8, 1);
        let card = json!({"question": "Your fleet works.", "options": [],
            "rule": "product choice", "why": "w"});
        let card = log.add(root, "ask.raised", card);
        let yes = json!({"answer": "yes", "msg": "01J"});
        log.with(ME, "ask.answered", yes, &[("re", &card)]);
        let done = json!({"to": ME, "kind": "DONE", "ref": test, "text": card});
        log.add(root, "msg.sent", done);
        log.task("task:r/n", "completed");
        closed(&mut log, X);
        log.add(
            "host:h",
            "worktree.gone",
            json!({"host": "h", "path": "/w/a"}),
        );
        let nothing = Period {
            days: Some(7),
            decisions: Some(Decided::default()),
            merged: Some(0),
            asked: Some(0),
            ..Period::default()
        };
        assert_eq!(log.week(), nothing);
        assert_eq!(log.report().since.settled, None);

        // A later agent of the same name does work of the person.
        log.day = 11;
        spawn(&mut log, W, None);
        log.give(W, "task:r/2");
        log.settled(W, "task:r/2");
        log.hung(W, 90);
        log.sent_back(W, 9, 1);
        closed(&mut log, W);
        let one = Apart { all: 1, apart: 1 };
        let p = log.week();
        assert_eq!((p.settled, p.hung, p.sent_back), (one, one, one));
        assert_eq!(p.closed, 1);
    }

    /// The sum counts from 27 December, and says so where the period begins earlier; a log that
    /// begins later says nothing.
    #[test]
    fn the_time_saved_counts_from_the_first_day_it_can() {
        let day = |d: &str| -> DateTime<Utc> { format!("2026-12-{d}T12:00:00Z").parse().unwrap() };
        let of = |first: &str| {
            let mut log = Log::new();
            log.give(W, "task:r/1");
            log.task("task:r/1", "completed");
            for e in &mut log.events {
                e.ts = day(first);
            }
            let n = log.events.len();
            log.give(X, "task:r/2");
            log.task("task:r/2", "completed");
            for e in &mut log.events[n..] {
                e.ts = day("29");
            }
            let mut tally = Tally::default();
            log.events.iter().for_each(|e| tally.add(e));
            tally.kinds(&Held::default(), day("30"))
        };
        let since = Some(crate::saved::first_day());
        for (first, minutes, since) in [("26", 2, since), ("28", 4, None)] {
            let r = of(first);
            for p in &r.periods {
                assert_eq!(p.tasks, 2);
                let s = p.saved.as_ref().unwrap();
                assert_eq!(
                    (s.minutes, s.since),
                    (minutes, since),
                    "{first} {:?}",
                    p.days
                );
            }
            let mut out = String::new();
            rows(&r, &mut out);
            let says = out.contains("about 2 minutes since 27 December");
            assert_eq!(says, since.is_some(), "{out}");
        }
        assert!(
            Tally::default().kinds(&Held::default(), day("30")).periods[0]
                .saved
                .is_none()
        );
    }

    #[test]
    fn a_period_counts_its_days_and_a_hub_from_before_has_no_rows() {
        let mut log = Log::new();
        log.day = 1;
        log.give(W, "task:r/1");
        log.task("task:r/1", "completed");
        let r = log.report();
        let tasks: Vec<_> = r.periods.iter().map(|p| (p.days, p.tasks)).collect();
        assert_eq!(tasks, [(Some(7), 0), (Some(30), 1), (None, 1)]);
        assert_eq!(r.since.tasks, "2026-03-01".parse().ok());
        // This log began before cards named the task they are about; a later one is whole.
        assert_eq!(r.since.log, "2026-03-10".parse().ok());
        assert_eq!(r.since.cards, "2026-12-23".parse().ok());
        let mut young = Tally::default();
        let mut one = log.events[0].clone();
        one.ts = "2027-02-01T09:00:00Z".parse().unwrap();
        young.add(&one);
        let since = young.kinds(&Held::default(), one.ts).since;
        assert_eq!(since.cards, "2027-02-01".parse().ok());
        assert_eq!((r.periods[2].tokens, r.since.tokens), (None, None));

        // What the page shows beside them, for the days it has no rows of.
        for day in ["2026-03-01", "2026-03-11"] {
            let used = json!({"host": "h", "agent": W, "day": day,
                "models": [{"model": "m", "output": 5}, {"model": "n"}]});
            log.add("host:h", "tokens.used", used);
        }
        log.merged(7);
        log.add(LEAD, "ask.raised", json!({"question": "?", "options": []}));
        log.day = 11;
        log.merged(8);
        let r = log.report();
        let of = |p: &Period| (p.tokens, p.merged, p.asked);
        let (few, all) = ((Some(5), Some(1), Some(0)), (Some(10), Some(2), Some(1)));
        assert_eq!(
            r.periods.iter().map(of).collect::<Vec<_>>(),
            [few, all, all]
        );
        assert_eq!(r.since.tokens, "2026-03-01".parse().ok());
        let mut now = super::super::Report {
            kinds: Some(r),
            ..Default::default()
        };
        assert!(super::super::render(&now).contains("tasks finished"));
        now.kinds = None;
        assert!(!super::super::render(&now).contains("tasks finished"));
    }
}
