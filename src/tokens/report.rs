//! `agent-fleet stats --tokens` (#1721): `State.tokens` summed per task, per lead with its team,
//! and per day and model. Output and input are never added together.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Days, NaiveDate};
use serde::Serialize;

use crate::agent_id::short;
use crate::event::{Level, TokenGap};
use crate::prices::{Cost, Table};
use crate::state::{State, TokenCount};

/// The task rows printed; `--json` has them all.
const TASKS_SHOWN: usize = 20;

/// A sum of counts. An absent count adds nothing and names why the sum is partial.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Sum {
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
    /// Why the sum is partial; empty when it is whole.
    pub partial: BTreeSet<&'static str>,
    /// The list price of these counts; absent where no price was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<Cost>,
}

const NO_COUNTS: &str = "a program that tells no counts did some of the work";
const UNREAD: &str = "a session file could not be read, or was gone";
const ABSENT: &str = "a program does not tell one of the four counts";

impl Sum {
    fn count(&mut self, c: &TokenCount, prices: Option<&Table>) {
        if let Some(table) = prices {
            self.cost.get_or_insert_default().add(c, table);
        }
        for (to, n) in [
            (&mut self.input, c.input),
            (&mut self.cache_write, c.cache_write),
            (&mut self.cache_read, c.cache_read),
            (&mut self.output, c.output),
        ] {
            match n {
                Some(n) => *to = to.saturating_add(n),
                None => {
                    self.partial.insert(ABSENT);
                }
            }
        }
    }

    fn gaps<'a>(&mut self, gaps: impl IntoIterator<Item = &'a TokenGap>) {
        for g in gaps {
            self.partial.insert(match g {
                TokenGap::Program => NO_COUNTS,
                TokenGap::Unread => UNREAD,
            });
        }
    }

    fn merge(&mut self, other: &Sum) {
        if let Some(cost) = &other.cost {
            self.cost.get_or_insert_default().merge(cost);
        }
        for (to, n) in [
            (&mut self.input, other.input),
            (&mut self.cache_write, other.cache_write),
            (&mut self.cache_read, other.cache_read),
            (&mut self.output, other.output),
        ] {
            *to = to.saturating_add(n);
        }
        self.partial.extend(&other.partial);
    }

    pub fn all_input(&self) -> u64 {
        self.input
            .saturating_add(self.cache_write)
            .saturating_add(self.cache_read)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskRow {
    pub task: String,
    pub title: String,
    #[serde(flatten)]
    pub sum: Sum,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeadRow {
    pub lead: String,
    /// The agents under it that spent, by declared role, at any depth.
    pub agents: usize,
    pub own_output: u64,
    /// The lead and its team.
    #[serde(flatten)]
    pub sum: Sum,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoleRow {
    /// The role its spawn named, else the one its level says.
    pub role: String,
    #[serde(flatten)]
    pub sum: Sum,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayRow {
    pub day: NaiveDate,
    pub model: String,
    #[serde(flatten)]
    pub sum: Sum,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Report {
    /// The first and the last day counted; absent when nothing is.
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub total: Sum,
    /// The share of agents that held no task, a lead's own work among it.
    pub no_task: Sum,
    /// Largest output first.
    pub tasks: Vec<TaskRow>,
    /// Largest team output first. A lead's row holds the rows of the leads under it.
    pub leads: Vec<LeadRow>,
    pub days: Vec<DayRow>,
    /// Largest output first; empty while no spawn has named a role (#2823).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<RoleRow>,
    /// The day the price table was read; absent while nothing counted can be priced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priced_on: Option<String>,
}

/// The days a task's number on the board counts, and a lead's (`view`).
const BOARD_TASK_DAYS: u64 = crate::state::TOKEN_DAYS as u64;
pub const BOARD_TEAM_DAYS: u64 = 7;
/// The rows of the Stats card's two lists.
const CARD_TASKS: usize = 5;
const CARD_LEADS: usize = 10;
/// The colours the card has; the models past them are one, `other`.
const CARD_MODELS: usize = 7;

/// A sum as the board draws it. A count is absent where it is unknown: a partial sum of nothing.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shown {
    pub output: Option<u64>,
    /// All input: new, written to the cache and read from it.
    pub input: Option<u64>,
    /// Why the true numbers are higher; empty when these are whole.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub partial: BTreeSet<&'static str>,
    /// The list price in words; absent while nothing shown beside it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    /// The part of these counts that is not at list price.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off: Option<OffList>,
}

/// Tokens not at list price, and the words their writer gave for it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OffList {
    pub tokens: u64,
    pub why: BTreeSet<String>,
}

/// What a price on the page is read from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Priced {
    /// The day the vendors' pages were read.
    pub on: String,
    /// Some rows are this machine's own.
    pub own: bool,
}

impl Priced {
    fn of(table: &Table) -> Self {
        Self {
            on: table.read.clone(),
            own: !table.own.is_empty(),
        }
    }
}

impl Shown {
    /// `priced`: whether the page says prices at all.
    fn of(s: &Sum, priced: bool) -> Self {
        let known = |n: u64| (n > 0 || s.partial.is_empty()).then_some(n);
        Self {
            output: known(s.output),
            input: known(s.all_input()),
            partial: s.partial.clone(),
            price: priced.then(|| s.price()),
            off: s
                .cost
                .as_ref()
                .filter(|c| priced && c.off_list > 0)
                .map(|c| OffList {
                    tokens: c.off_list,
                    why: c.off_list_why.clone(),
                }),
        }
    }
}

impl Sum {
    /// The list price in words. Without counts it is nothing only where nothing is missing.
    fn price(&self) -> String {
        let partial = !self.partial.is_empty();
        match &self.cost {
            Some(c) => c.words(partial),
            None if partial => Cost::default().words(true),
            None => "$0.00".into(),
        }
    }

    fn has_price(&self) -> bool {
        self.cost.as_ref().is_some_and(|c| c.priced > 0)
    }

    /// Nothing spent and nothing missed.
    fn is_nothing(&self) -> bool {
        self.output == 0 && self.all_input() == 0 && self.partial.is_empty()
    }
}

/// The numbers `/board` carries: of each task it sends, and of each lead with its team.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OnBoard {
    pub tasks: BTreeMap<String, Shown>,
    /// Over the last `team_days` days.
    pub teams: BTreeMap<String, Shown>,
    pub team_days: u64,
    /// Absent while nothing on the board has a price.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priced: Option<Priced>,
}

/// `None` when nothing is counted: the board is then as it was.
pub fn on_board<T>(
    state: &State,
    today: NaiveDate,
    sent: &BTreeMap<String, T>,
    prices: &Table,
) -> Option<OnBoard> {
    if state.tokens.days.is_empty() {
        return None;
    }
    let can_price = can_price(state, since(today, BOARD_TASK_DAYS));
    let table = can_price.then_some(prices);
    // Built with every `/board`: only the tasks sent are summed, with no chain and no lead.
    let mut tasks: BTreeMap<&str, Sum> = BTreeMap::new();
    for entries in state.tokens.days.range(since(today, BOARD_TASK_DAYS)..) {
        for e in entries.1 {
            if let Some(t) = e.task.as_deref().filter(|t| sent.contains_key(*t)) {
                let sum = tasks.entry(t).or_default();
                sum.gaps(&e.gaps);
                e.models.iter().for_each(|c| sum.count(c, table));
            }
        }
    }
    let mut agents: BTreeMap<&str, Sum> = BTreeMap::new();
    for entries in state.tokens.days.range(since(today, BOARD_TEAM_DAYS)..) {
        for e in entries.1 {
            let sum = agents.entry(&e.agent).or_default();
            sum.gaps(&e.gaps);
            e.models.iter().for_each(|c| sum.count(c, table));
        }
    }
    let tasks: Vec<_> = tasks.into_iter().filter(|(_, s)| !s.is_nothing()).collect();
    let teams: Vec<_> = leads(state, &agents)
        .into_iter()
        .filter(|l| !l.sum.is_nothing())
        .collect();
    let priced =
        tasks.iter().any(|(_, s)| s.has_price()) || teams.iter().any(|l| l.sum.has_price());
    Some(OnBoard {
        tasks: tasks
            .iter()
            .map(|(id, s)| (id.to_string(), Shown::of(s, priced)))
            .collect(),
        teams: teams
            .into_iter()
            .map(|l| (l.lead, Shown::of(&l.sum, priced)))
            .collect(),
        team_days: BOARD_TEAM_DAYS,
        priced: priced.then(|| Priced::of(prices)),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CardRow {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub sum: Shown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CardModel {
    pub model: String,
    pub output: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CardDay {
    pub day: NaiveDate,
    /// Output by model, in the order of `Card::models`.
    pub output: Vec<u64>,
}

/// `GET /tokens`: the Stats card.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Card {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub total: Shown,
    /// Largest output first.
    pub models: Vec<CardModel>,
    pub days: Vec<CardDay>,
    pub leads: Vec<CardRow>,
    pub tasks: Vec<CardRow>,
    /// Absent while nothing of the period has a price.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priced: Option<Priced>,
}

/// `None` when nothing is counted in these days.
pub fn card(state: &State, today: NaiveDate, days: u64, prices: &Table) -> Option<Card> {
    let r = report(state, today, days, Some(prices));
    let priced = r.total.has_price();
    let (from, to) = (r.from?, r.to?);
    let mut models: BTreeMap<&str, u64> = BTreeMap::new();
    for d in &r.days {
        let n = models.entry(&d.model).or_default();
        *n = n.saturating_add(d.sum.output);
    }
    let mut costs: BTreeMap<&str, Sum> = BTreeMap::new();
    for d in &r.days {
        costs.entry(&d.model).or_default().merge(&d.sum);
    }
    let mut models: Vec<CardModel> = models
        .into_iter()
        .map(|(model, output)| CardModel {
            model: model.to_string(),
            output,
            price: priced.then(|| costs[model].price()),
        })
        .collect();
    models.sort_by_key(|m| std::cmp::Reverse(m.output));
    let mut by_day: BTreeMap<NaiveDate, Vec<u64>> = BTreeMap::new();
    for d in &r.days {
        let row = by_day.entry(d.day).or_insert_with(|| vec![0; models.len()]);
        if let Some(i) = models.iter().position(|m| m.model == d.model) {
            row[i] = d.sum.output;
        }
    }
    if models.len() > CARD_MODELS {
        let rest = models.split_off(CARD_MODELS - 1);
        let mut others = Sum::default();
        for m in &rest {
            others.merge(&costs[m.model.as_str()]);
        }
        models.push(CardModel {
            model: "other".into(),
            output: rest.iter().map(|m| m.output).fold(0, u64::saturating_add),
            price: priced.then(|| others.price()),
        });
        for row in by_day.values_mut() {
            let rest = row.split_off(CARD_MODELS - 1);
            row.push(rest.into_iter().fold(0, u64::saturating_add));
        }
    }
    let leads = r.leads.iter().filter(|l| !l.sum.is_nothing());
    let tasks = r.tasks.iter().filter(|t| !t.sum.is_nothing());
    Some(Card {
        from,
        to,
        total: Shown::of(&r.total, priced),
        priced: priced.then(|| Priced::of(prices)),
        days: by_day
            .into_iter()
            .map(|(day, output)| CardDay { day, output })
            .collect(),
        leads: leads
            .take(CARD_LEADS)
            .map(|l| CardRow {
                id: l.lead.clone(),
                name: short(&l.lead).to_string(),
                sum: Shown::of(&l.sum, priced),
            })
            .collect(),
        tasks: tasks
            .take(CARD_TASKS)
            .map(|t| {
                let code = t.task.strip_prefix("task:").unwrap_or(&t.task);
                CardRow {
                    id: t.task.clone(),
                    name: format!("{code} {}", t.title).trim_end().to_string(),
                    sum: Shown::of(&t.sum, priced),
                }
            })
            .collect(),
        models,
    })
}

/// The first day of the `days` that end at `today`.
fn since(today: NaiveDate, days: u64) -> NaiveDate {
    today
        .checked_sub_days(Days::new(days.saturating_sub(1)))
        .unwrap_or(NaiveDate::MIN)
}

/// Each lead with its team, of what each agent spent; largest team output first. One walk up
/// each agent's chain: the cost grows with the agents and their depth, not with the leads.
fn leads(state: &State, agents: &BTreeMap<&str, Sum>) -> Vec<LeadRow> {
    // A lead is one of a lead level, or one that an agent that spent stands under.
    let chains: Vec<(&str, &Sum, Vec<&str>)> = agents
        .iter()
        .map(|(&a, s)| (a, s, state.chain(a)))
        .collect();
    let row = |lead: &str| LeadRow {
        lead: lead.to_string(),
        agents: 0,
        own_output: agents.get(lead).map_or(0, |s| s.output),
        sum: Sum::default(),
    };
    let mut rows: BTreeMap<&str, LeadRow> = BTreeMap::new();
    for &lead in chains.iter().flat_map(|(_, _, chain)| chain) {
        rows.entry(lead).or_insert_with(|| row(lead));
    }
    for &a in agents.keys() {
        let role = state.roles.get(a);
        if role.is_some_and(|r| r.level != Level::Implementer) {
            rows.entry(a).or_insert_with(|| row(a));
        }
    }
    for (a, s, chain) in &chains {
        for &lead in chain {
            if let Some(row) = rows.get_mut(lead) {
                row.agents += usize::from(lead != *a);
                row.sum.merge(s);
            }
        }
        // A lead's own spending is in its row once.
        if !chain.contains(a)
            && let Some(row) = rows.get_mut(a)
        {
            row.sum.merge(s);
        }
    }
    let mut rows: Vec<LeadRow> = rows.into_values().collect();
    rows.sort_by_key(|l| std::cmp::Reverse(l.sum.output));
    rows
}

/// What each role spent since `start`. Empty while no spawn has named one: the rows of the
/// leads say the levels already.
fn roles(state: &State, start: NaiveDate, prices: Option<&Table>) -> Vec<RoleRow> {
    let entries = || state.tokens.days.range(start..).flat_map(|(_, e)| e);
    if entries().all(|e| e.role.is_none()) {
        return Vec::new();
    }
    let mut rows: BTreeMap<&str, Sum> = BTreeMap::new();
    for e in entries() {
        let by_level = || {
            if state.project_leads.values().any(|a| *a == e.agent) {
                return "project-lead";
            }
            match state.roles.get(&e.agent).map(|r| r.level) {
                Some(Level::RootCoordinator) => "coordinator",
                Some(Level::DomainLead | Level::ImplementationLead) => "goal-lead",
                Some(Level::Implementer) => "implementer",
                None => "no role",
            }
        };
        let sum = rows
            .entry(e.role.as_deref().unwrap_or_else(by_level))
            .or_default();
        sum.gaps(&e.gaps);
        e.models.iter().for_each(|c| sum.count(c, prices));
    }
    let mut rows: Vec<RoleRow> = (rows.into_iter())
        .map(|(role, sum)| RoleRow {
            role: role.to_string(),
            sum,
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.sum.output));
    rows
}

/// Whether a writer has said of any count since `start` what a price needs.
fn can_price(state: &State, start: NaiveDate) -> bool {
    state.tokens.days.range(start..).any(|(_, entries)| {
        entries
            .iter()
            .any(|e| e.models.iter().any(|c| c.billing.is_some()))
    })
}

/// The counts of the `days` days that end at `today`, with their price when `prices` is given
/// and a writer has said of any of them what a price needs: before that there is none to show.
pub fn report(state: &State, today: NaiveDate, days: u64, prices: Option<&Table>) -> Report {
    let start = since(today, days);
    let mut r = Report::default();
    let prices = prices.filter(|_| can_price(state, start));
    r.priced_on = prices.map(|p| p.read.clone());
    let mut tasks: BTreeMap<&str, Sum> = BTreeMap::new();
    let mut agents: BTreeMap<&str, Sum> = BTreeMap::new();
    let mut models: BTreeMap<(NaiveDate, &str), Sum> = BTreeMap::new();
    for (&day, entries) in state.tokens.days.range(start..) {
        r.from.get_or_insert(day);
        r.to = Some(day);
        for e in entries {
            let task = match &e.task {
                Some(t) => tasks.entry(t).or_default(),
                None => &mut r.no_task,
            };
            let agent = agents.entry(&e.agent).or_default();
            for s in [task, agent, &mut r.total] {
                s.gaps(&e.gaps);
                e.models.iter().for_each(|c| s.count(c, prices));
            }
            for c in &e.models {
                let s = models.entry((day, &c.model)).or_default();
                s.gaps(&e.gaps);
                s.count(c, prices);
            }
        }
    }

    r.tasks = tasks
        .into_iter()
        .map(|(id, sum)| TaskRow {
            task: id.to_string(),
            title: state.tasks.get(id).map_or("", |t| &t.title).to_string(),
            sum,
        })
        .collect();
    r.tasks.sort_by_key(|t| std::cmp::Reverse(t.sum.output));

    r.leads = leads(state, &agents);
    r.roles = roles(state, start, prices);

    r.days = models
        .into_iter()
        .map(|((day, model), sum)| DayRow {
            day,
            model: model.to_string(),
            sum,
        })
        .collect();
    r
}

pub(crate) fn count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..999_950 => format!("{:.1}k", n as f64 / 1e3),
        999_950..999_950_000 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.2}B", n as f64 / 1e9),
    }
}

/// `parts` shows input as its three parts, else as one number.
pub fn render(r: &Report, parts: bool) -> String {
    let (Some(from), Some(to)) = (r.from, r.to) else {
        return "no tokens counted in these days\n".into();
    };
    let head = if parts {
        ["output", "new input", "cache write", "cache read"].as_slice()
    } else {
        ["output", "all input"].as_slice()
    };
    let mut head: String = head.iter().map(|h| format!("{h:>12}")).collect();
    if r.priced_on.is_some() {
        head += &format!("{:>20}", "list price");
    }
    let nums = |s: &Sum| -> String {
        let n = if parts {
            vec![s.output, s.input, s.cache_write, s.cache_read]
        } else {
            vec![s.output, s.all_input()]
        };
        let mark = if s.partial.is_empty() { "" } else { " *" };
        let n: String = n.iter().map(|&n| format!("{:>12}", count(n))).collect();
        let price = match (&r.priced_on, &s.cost) {
            (Some(_), Some(c)) => format!("{:>20}", c.words(!s.partial.is_empty())),
            // No counts at all: nothing was spent only where nothing is missing.
            (Some(_), None) if s.partial.is_empty() => format!("{:>20}", "$0.00"),
            (Some(_), None) => format!("{:>20}", Cost::default().words(true)),
            (None, _) => String::new(),
        };
        format!("{n}{price}{mark}")
    };
    let mut out = format!("tokens, {from} to {to} (UTC)\n\n");
    out += &format!("{:<34}{head}\n", "all");
    out += &format!("{:<34}{}\n", "  total", nums(&r.total));
    out += &format!("{:<34}{}\n", "  of it on no task", nums(&r.no_task));

    out += &format!("\n{:<34}{head}\n", "per task");
    for t in r.tasks.iter().take(TASKS_SHOWN) {
        let name = t.task.strip_prefix("task:").unwrap_or(&t.task);
        out += &format!("{name:<34}{}  {}\n", nums(&t.sum), t.title);
    }
    if r.tasks.len() > TASKS_SHOWN {
        out += &format!("{} more tasks: --json\n", r.tasks.len() - TASKS_SHOWN);
    }

    out += &format!(
        "\n{:<20}{:>6}{:>8}{head}\n",
        "per lead with team", "agents", "own out"
    );
    for l in &r.leads {
        out += &format!(
            "{:<20}{:>6}{:>8}{}\n",
            short(&l.lead),
            l.agents,
            count(l.own_output),
            nums(&l.sum)
        );
    }

    if !r.roles.is_empty() {
        out += &format!("\n{:<34}{head}\n", "per role");
        for row in &r.roles {
            out += &format!("{:<34}{}\n", row.role, nums(&row.sum));
        }
    }

    out += &format!("\n{:<34}{head}\n", "per day and model");
    for d in &r.days {
        let name = format!("{} {}", d.day, d.model);
        out += &format!("{name:<34}{}\n", nums(&d.sum));
    }

    if let (Some(on), Some(cost)) = (&r.priced_on, &r.total.cost) {
        out += &format!(
            "\nlist price as read on {on}, not a bill: a subscription does not pay by token.\n"
        );
        if !cost.short.is_empty() {
            out += "not in the price:\n";
            for why in &cost.short {
                out += &format!("  {why}\n");
            }
        }
        for model in &cost.unknown_models {
            out += &format!("  no price for {model}\n");
        }
        if cost.off_list > 0 {
            let why: Vec<&str> = cost.off_list_why.iter().map(String::as_str).collect();
            out += &format!(
                "{} tokens not at list price: {}\n",
                count(cost.off_list),
                why.join(", ")
            );
        }
    }
    if !r.total.partial.is_empty() {
        out += "\n* partial, the true number is higher:\n";
        for why in &r.total.partial {
            out += &format!("  {why}\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Role, TokenEntry};

    fn entry(agent: &str, task: Option<&str>, output: u64) -> TokenEntry {
        TokenEntry {
            role: None,
            agent: agent.into(),
            task: task.map(Into::into),
            host: "h".into(),
            models: vec![TokenCount {
                model: "m".into(),
                effort: None,
                input: Some(1),
                cache_write: Some(2),
                cache_read: Some(3),
                output: Some(output),
                billing: None,
            }],
            gaps: Default::default(),
        }
    }

    /// #2823: a role of its own is a row of its own; with none named there are no rows.
    #[test]
    fn a_named_role_is_a_row_of_its_own() {
        let mut s = State::default();
        let day = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let entry = |agent: &str, role: Option<&str>, output| TokenEntry {
            agent: agent.into(),
            host: "h".into(),
            role: role.map(Into::into),
            models: vec![TokenCount {
                model: "m".into(),
                output: Some(output),
                ..Default::default()
            }],
            ..Default::default()
        };
        s.tokens.days.insert(day, vec![entry("a", None, 1)]);
        assert!(report(&s, day, 1, None).roles.is_empty());
        let both = vec![entry("a", None, 1), entry("b", Some("reader"), 5)];
        s.tokens.days.insert(day, both);
        let got = report(&s, day, 1, None);
        let rows: Vec<(&str, u64)> = (got.roles.iter())
            .map(|r| (r.role.as_str(), r.sum.output))
            .collect();
        assert_eq!(rows, [("reader", 5), ("no role", 1)]);
        assert!(render(&got, false).contains("per role"));
    }

    #[test]
    fn sums_by_task_team_and_day_and_says_why_a_total_is_partial() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap();
        let mut s = State::default();
        for (agent, level, lead) in [
            ("agent:h/s/root", Level::RootCoordinator, None),
            ("agent:h/s/lead", Level::DomainLead, Some("agent:h/s/root")),
            ("agent:h/s/w", Level::Implementer, Some("agent:h/s/lead")),
        ] {
            let role = Role {
                level,
                lead: lead.map(Into::into),
                domain: None,
                by: "host:h".into(),
                since: Default::default(),
            };
            s.roles.insert(agent.into(), role);
        }
        let mut blind = entry("agent:h/s/w", Some("task:p/2"), 0);
        blind.models[0].output = None;
        blind.gaps.insert(TokenGap::Program);
        s.tokens
            .days
            .insert(day(1), vec![entry("agent:h/s/w", Some("task:p/1"), 100)]);
        s.tokens.days.insert(
            day(9),
            vec![
                entry("agent:h/s/w", Some("task:p/1"), 10),
                entry("agent:h/s/lead", None, 5),
                blind,
            ],
        );

        let all = report(&s, day(9), 30, None);
        assert_eq!((all.total.output, all.total.all_input()), (115, 24));
        assert_eq!(all.no_task.output, 5);
        assert_eq!(all.tasks[0].task, "task:p/1");
        assert_eq!(all.tasks[0].sum.output, 110);
        assert!(all.tasks[0].sum.partial.is_empty());
        assert_eq!(
            all.tasks[1].sum.partial,
            BTreeSet::from([ABSENT, NO_COUNTS])
        );
        let lead = all
            .leads
            .iter()
            .find(|l| l.lead.ends_with("/lead"))
            .unwrap();
        assert_eq!((lead.agents, lead.own_output, lead.sum.output), (1, 5, 115));
        let root = all
            .leads
            .iter()
            .find(|l| l.lead.ends_with("/root"))
            .unwrap();
        assert_eq!((root.agents, root.own_output, root.sum.output), (2, 0, 115));
        assert_eq!(all.leads.len(), 2);
        assert_eq!(all.days.len(), 2);

        // The window drops the first day.
        assert_eq!(report(&s, day(9), 7, None).total.output, 15);
        let text = render(&all, false);
        assert!(
            text.contains("* partial") && text.contains(NO_COUNTS),
            "{text}"
        );
        assert!(render(&all, true).contains("cache read"));
        assert_eq!(count(999_949), "999.9k");
        assert_eq!(count(999_950), "1.0M");
    }

    /// Before any writer says what a price needs, `stats` has no price at all.
    #[test]
    fn a_price_is_shown_only_once_a_count_can_have_one() {
        let day = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap();
        let table = Table::load(None).unwrap();
        let mut s = State::default();
        let mut old = entry("agent:h/s/w", Some("task:p/1"), 1_000_000);
        old.models[0].model = "claude-opus-5-6".into();
        s.tokens.days.insert(day, vec![old.clone()]);
        let r = report(&s, day, 7, Some(&table));
        assert_eq!((&r.priced_on, &r.total.cost), (&None, &None));
        assert!(!render(&r, false).contains("price"));

        let mut new = entry("agent:h/s/w", Some("task:p/2"), 1_000_000);
        new.models[0].model = "claude-opus-5-6".into();
        new.models[0].billing = Some(crate::state::Billing {
            cache_write_long: Some(0),
            ..Default::default()
        });
        // Work only of a program that tells no counts: a gap, and no model.
        let mut blind = entry("agent:h/s/w", Some("task:p/3"), 0);
        blind.models.clear();
        blind.gaps.insert(TokenGap::Program);
        s.tokens.days.insert(day, vec![old, new, blind]);
        let text = render(&report(&s, day, 7, Some(&table)), false);
        let line = |name: &str| text.lines().find(|l| l.starts_with(name)).unwrap();
        assert!(line("p/1").contains("price unknown"), "{text}");
        assert!(line("p/3").contains("price unknown"), "{text}");
        assert!(line("p/2").contains("$20.00"), "{text}");
        assert!(line("  total").contains("at least $20.00"), "{text}");
        assert!(text.contains(&table.read), "{text}");
        assert!(text.contains("counted before prices were"), "{text}");
    }

    /// The page says nothing of a price until something on it has one.
    #[test]
    fn the_board_and_the_card_carry_a_price_only_once_there_is_one() {
        let day = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap();
        let table = Table::load(None).unwrap();
        let mut s = State::default();
        let mut old = entry("agent:h/s/w", Some("task:p/1"), 1_000_000);
        old.models[0].model = "claude-opus-5-6".into();
        s.tokens.days.insert(day, vec![old.clone()]);
        let sent: BTreeMap<String, ()> = [("task:p/1".into(), ()), ("task:p/2".into(), ())].into();
        let json = serde_json::to_string(&on_board(&s, day, &sent, &table).unwrap()).unwrap();
        assert!(!json.contains("price"), "{json}");
        let json = serde_json::to_string(&card(&s, day, 7, &table).unwrap()).unwrap();
        assert!(!json.contains("price"), "{json}");

        let mut new = entry("agent:h/s/w", Some("task:p/2"), 1_000_000);
        new.models[0].model = "claude-opus-5-6".into();
        new.models[0].billing = Some(crate::state::Billing {
            cache_write_long: Some(0),
            off_list: vec![crate::state::OffList {
                why: "fast".into(),
                output: Some(400_000),
                ..Default::default()
            }],
            ..Default::default()
        });
        s.tokens.days.insert(day, vec![old, new]);
        let board = on_board(&s, day, &sent, &table).unwrap();
        assert_eq!(board.priced.as_ref().unwrap().on, table.read);
        assert_eq!(
            board.tasks["task:p/1"].price.as_deref(),
            Some("price unknown")
        );
        let part = &board.tasks["task:p/2"];
        assert_eq!(part.price.as_deref(), Some("at least $12.00"));
        assert_eq!(part.off.as_ref().unwrap().tokens, 400_000);
        let card = card(&s, day, 7, &table).unwrap();
        assert_eq!(card.total.price.as_deref(), Some("at least $12.00"));
        assert_eq!(card.models[0].price.as_deref(), Some("at least $12.00"));
    }

    #[test]
    fn what_the_board_draws_says_unknown_and_not_zero() {
        let day = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap();
        let mut s = State::default();
        let mut blind = entry("agent:h/s/w", Some("task:p/2"), 0);
        blind.models.clear();
        blind.gaps.insert(TokenGap::Program);
        let rows = vec![entry("agent:h/s/w", Some("task:p/1"), 100), blind];
        s.tokens.days.insert(day, rows);

        let sent: BTreeMap<String, ()> = [("task:p/2".to_string(), ())].into();
        let board = on_board(&s, day, &sent, &Table::load(None).unwrap()).unwrap();
        assert_eq!(board.tasks.len(), 1, "only the tasks sent");
        let blind = &board.tasks["task:p/2"];
        assert_eq!((blind.output, blind.input), (None, None));
        assert_eq!(blind.partial, BTreeSet::from([NO_COUNTS]));

        let card = card(&s, day, 7, &Table::load(None).unwrap()).unwrap();
        assert_eq!((card.total.output, card.total.input), (Some(100), Some(6)));
        assert_eq!(card.models[0].output, 100);
        assert_eq!(card.days[0].output, [100]);
        assert_eq!(card.tasks[0].name, "p/1");
        let table = Table::load(None).unwrap();
        assert!(super::card(&State::default(), day, 7, &table).is_none());
        assert!(on_board(&State::default(), day, &sent, &table).is_none());
    }
}
