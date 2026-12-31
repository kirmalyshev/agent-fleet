//! What the fleet did, by name (#2725): the lists under the numbers of `kinds`. The tally keeps
//! the ids of the events that hold the words, never the words: they are read from the log for the
//! rows that are shown ([`Tally::names`], then [`fill`]). A line of a question, an answer or a
//! report is cut by [`line`], so that no path or address at its start leaves the hub.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Days, Duration, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};

use super::Tally;
use super::field::ROWS_MOST;
use super::kinds::{Kinds, Tell, decided};
use crate::agent_id::short;
use crate::event::{Body, Event, Known};
use crate::prices::{Cost, Table};
use crate::state::decisions::Book;
use crate::state::{GoalPhase, State};

/// The rows of each list before its "All" is asked for.
pub const NEWEST: usize = 3;
/// The most characters of a line.
const LINE: usize = 300;
/// The most a lead-in before a path takes, its colon counted in.
const LEAD_IN: usize = 80;
/// How long after its task ended an agent's report still counts as that task's.
const REPORT_AFTER: Duration = Duration::minutes(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum List {
    GoalsReached,
    /// Open now, whatever the period.
    GoalsOpen,
    /// The person's decisions on a product choice.
    Decisions,
    Tasks,
    /// Tasks that ended with a report and no change. Some are missed, none is made up.
    Reports,
    Folders,
    /// Changes merged; `id` is `<owner/repo>#<n>`.
    Changes,
    /// Those of them a reviewer sent back first.
    SentBack,
    /// Questions one agent asked and another settled.
    Settled,
    /// The tasks tokens were written for, the most first.
    Tokens,
}

impl List {
    pub const ALL: [List; 10] = [
        Self::GoalsReached,
        Self::GoalsOpen,
        Self::Decisions,
        Self::Tasks,
        Self::Reports,
        Self::Folders,
        Self::Changes,
        Self::SentBack,
        Self::Settled,
        Self::Tokens,
    ];
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Names {
    /// The first day; absent: the whole log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<NaiveDate>,
    /// A list with nothing in it is not here.
    pub lists: BTreeMap<List, Rows>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Rows {
    /// How many there are; `rows` may hold fewer.
    pub n: u64,
    /// The newest first; of `tokens` the largest.
    pub rows: Vec<Row>,
}

/// One line. What the log does not say is absent.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Row {
    /// Its task, goal or question; for a folder its name.
    pub id: String,
    /// When it ended; of an open goal, when it was made; of `tokens` the last day of them.
    pub at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The title of the task, the words of the goal, or the question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The answer, or the report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
    /// Who asked, or leads the goal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// What the models wrote for the task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Their list price, only where every one of them has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    /// A task with a card for the person.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub asked_you: bool,
    /// The event that holds `said`, until `fill` has read it; `text` is that of `id`.
    #[serde(skip)]
    said_in: Option<String>,
}

/// One `CHANGES` that sent a change back, whole.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SentBack {
    pub at: DateTime<Utc>,
    pub by: String,
    pub text: String,
}

/// What the lists need of the state and the decisions, taken while they are held.
#[derive(Debug, Default)]
pub struct Held {
    reached: Vec<Row>,
    open: Vec<Row>,
    decisions: Vec<Row>,
    /// The pull requests each task's title and link name.
    named: BTreeMap<String, Vec<Pull>>,
    /// What was written for each task, by day.
    tokens: Vec<(NaiveDate, String, u64, Cost)>,
}

impl Held {
    pub fn of(state: &State, book: Option<&Book>, prices: &Table) -> Self {
        let mut held = Self::default();
        for (day, entries) in &state.tokens.days {
            for e in entries {
                let Some(task) = &e.task else { continue };
                let mut cost = Cost::default();
                e.models.iter().for_each(|m| cost.add(m, prices));
                let output = e.models.iter().filter_map(|m| m.output).sum();
                held.tokens.push((*day, task.clone(), output, cost));
            }
        }
        for (task, t) in &state.tasks {
            let mut pulls = pulls_in(&t.title);
            pulls.extend(t.url.as_deref().map(pulls_in).unwrap_or_default());
            if !pulls.is_empty() {
                held.named.insert(task.clone(), pulls);
            }
        }
        for (id, goal) in &state.goals {
            let row = |at: DateTime<Utc>| Row {
                id: id.clone(),
                at,
                project: Some(goal.project.clone()),
                text: line(&goal.words.text),
                by: goal.answers().lead().map(|a| short(a).to_string()),
                ..Row::default()
            };
            match goal.phase() {
                GoalPhase::Open | GoalPhase::Closing(_) => held.open.push(row(goal.made)),
                GoalPhase::Reached { at, .. } => held.reached.push(row(*at)),
                GoalPhase::Proposed | GoalPhase::Dropped { .. } => {}
            }
        }
        let answers = book.into_iter().flat_map(decided);
        held.decisions = answers
            .filter_map(|e| {
                Some(Row {
                    id: e.ask.clone()?,
                    at: e.at,
                    project: Some(e.project.clone()),
                    text: e.question.as_deref().and_then(line),
                    said: line(&e.words),
                    ..Row::default()
                })
            })
            .collect();
        held
    }
}

impl Names {
    /// The titles of the tasks shown.
    pub fn titles(&mut self, state: &State) {
        for list in [List::Tasks, List::Reports, List::Tokens] {
            for row in self
                .lists
                .get_mut(&list)
                .into_iter()
                .flat_map(|l| &mut l.rows)
            {
                if let Some(t) = state.tasks.get(&row.id) {
                    row.text = (t.title != row.id).then(|| t.title.clone());
                    row.url = t.url.clone();
                }
            }
        }
    }

    /// Reads the words of the rows shown; `event` gives the logged one of an id.
    pub fn fill(&mut self, event: impl Fn(&str) -> Result<Option<Event>>) -> Result<()> {
        for (list, rows) in &mut self.lists {
            for row in &mut rows.rows {
                if *list == List::Settled {
                    row.text = event(&row.id)?
                        .and_then(|e| words(&e))
                        .and_then(|t| line(&t));
                }
                if let Some(id) = row.said_in.take() {
                    row.said = event(&id)?.and_then(|e| words(&e)).and_then(|t| line(&t));
                }
            }
        }
        Ok(())
    }
}

/// The tasks something was written for since `from`.
fn written(tokens: &[(NaiveDate, String, u64, Cost)], from: Option<NaiveDate>) -> Vec<Row> {
    let mut tasks: BTreeMap<&str, (NaiveDate, u64, Cost)> = BTreeMap::new();
    for (day, task, output, cost) in tokens {
        if from.is_none_or(|from| *day >= from) {
            let sum = tasks.entry(task).or_default();
            sum.0 = sum.0.max(*day);
            sum.1 = sum.1.saturating_add(*output);
            sum.2.merge(cost);
        }
    }
    let row = |(task, (day, output, cost)): (&str, (NaiveDate, u64, Cost))| Row {
        id: task.to_string(),
        at: day.and_time(NaiveTime::MIN).and_utc(),
        project: project_of(task),
        tokens: Some(output),
        price: cost.is_whole().then(|| cost.words(false)),
        ..Row::default()
    };
    let some = tasks.into_iter().filter(|(_, (_, output, _))| *output > 0);
    some.map(row).collect()
}

/// The project in a task's id.
fn project_of(task: &str) -> Option<String> {
    let (project, _) = task.strip_prefix("task:")?.split_once('/')?;
    Some(project.to_string())
}

/// What a question, an answer or a tell says.
fn words(e: &Event) -> Option<String> {
    match &e.body {
        Body::Known(Known::AskRaised(a)) => Some(a.question.clone()),
        Body::Known(Known::AskAnswered(a)) => Some(a.answer.clone()),
        Body::Known(Known::MsgSent(m)) => Some(m.text.clone()),
        _ => None,
    }
}

/// `text` as one line: a web address or a file path it begins with goes, with the punctuation
/// after it, and so does a short lead-in that ends in a colon before one. Absent when nothing is
/// left. One further on stays.
pub fn line(text: &str) -> Option<String> {
    let whole = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut rest = whole.as_str();
    while let Some(after) = after_place(rest) {
        rest = after;
    }
    let mut cut: String = rest.chars().take(LINE).collect();
    if cut.len() < rest.len() {
        cut.push('…');
    }
    (!cut.is_empty()).then_some(cut)
}

/// What follows the address or path `text` begins with, or has right after a lead-in.
fn after_place(text: &str) -> Option<&str> {
    let place = |s: &str| {
        let word = s.split(' ').next().unwrap_or(s);
        let is = word.starts_with("http://")
            || word.starts_with("https://")
            || word.starts_with("~/")
            || word
                .strip_prefix('/')
                .is_some_and(|w| w.find('/').is_some_and(|i| i > 0));
        is.then_some(word.len())
    };
    let lead_ins = text.match_indices(": ").map(|(i, _)| i + 2);
    let starts = std::iter::once(0)
        .chain(lead_ins)
        .take_while(|&i| i == 0 || text[..i - 1].chars().count() <= LEAD_IN);
    for start in starts {
        if let Some(n) = place(&text[start..]) {
            let after = &text[start + n..];
            return Some(after.trim_start_matches([' ', '.', ',', ';', ':', ')']));
        }
    }
    None
}

/// A pull request that free text names.
#[derive(Debug, Clone, PartialEq)]
enum Pull {
    /// A link to one, of any forge.
    Link,
    /// `<repo>#<n>`, with or without its owner, in lower case: an issue is written so too.
    Number(String, u64),
}

/// The pull requests `text` may name; a number alone is mostly an issue and names none.
fn pulls_in(text: &str) -> Vec<Pull> {
    let is_slug = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '#');
    let number = |s: &str| {
        let digits = s.split(|c: char| !c.is_ascii_digit()).next()?;
        digits.parse::<u64>().ok()
    };
    let word = |w: &str| {
        let link = ["/pull/", "/pulls/", "/merge_requests/"];
        let mut after = link.iter().filter_map(|l| w.split_once(l));
        if w.contains("://") && after.any(|(_, n)| number(n).is_some()) {
            return Some(Pull::Link);
        }
        let (repo, n) = w.split(|c| !is_slug(c)).find_map(|s| {
            let (repo, n) = s.split_once('#')?;
            (!repo.is_empty()).then_some((repo, n))
        })?;
        let n = number(n.strip_prefix("pr").unwrap_or(n))?;
        Some(Pull::Number(repo.to_ascii_lowercase(), n))
    };
    text.split_whitespace().filter_map(word).collect()
}

/// Whether `title` names `#<n>`, whole.
fn names_number(title: &str, n: u64) -> bool {
    let key = format!("#{n}");
    title
        .match_indices(&key)
        .any(|(i, _)| !title[i + key.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

impl Tally {
    /// The lists of the last `days`, today counted; `None`: the whole log. `only`: that list with
    /// all its rows; else the newest of each. The titles and words are still to be read.
    pub fn names(
        &self,
        held: Held,
        now: DateTime<Utc>,
        days: Option<u64>,
        only: Option<List>,
    ) -> Names {
        let k = &self.kinds;
        let from = days.and_then(|n| now.date_naive().checked_sub_days(Days::new(n.max(1) - 1)));
        let within = |at: DateTime<Utc>| from.is_none_or(|from| at.date_naive() >= from);
        let wanted = |list: List| only.is_none_or(|o| o == list);
        let product = |ask: &str| {
            let rule = k.asks.get(ask).and_then(|a| a.rule.as_deref());
            !k.is_test_card(ask) && rule.is_some_and(crate::decide::is_product_choice)
        };
        let mut names = Names {
            from,
            ..Names::default()
        };
        for list in List::ALL.into_iter().filter(|l| wanted(*l)) {
            let mut rows: Vec<Row> = match list {
                List::GoalsReached => held.reached.clone(),
                List::GoalsOpen => held.open.clone(),
                List::Decisions => {
                    let all = held.decisions.iter().filter(|r| product(&r.id));
                    all.cloned().collect()
                }
                List::Tasks => self.tasks(),
                List::Reports => self.reports(&held.named),
                List::Folders => folders(k),
                List::Changes => self.merged(false),
                List::SentBack => self.merged(true),
                List::Settled => settled(k),
                List::Tokens => written(&held.tokens, from),
            };
            rows.retain(|r| list == List::GoalsOpen || within(r.at));
            if rows.is_empty() {
                continue;
            }
            rows.sort_by(|a, b| {
                let key = |r: &Row| (r.tokens, r.at);
                key(b).cmp(&key(a)).then_with(|| a.id.cmp(&b.id))
            });
            let n = rows.len() as u64;
            rows.truncate(if only.is_some() { ROWS_MOST } else { NEWEST });
            names.lists.insert(list, Rows { n, rows });
        }
        names
    }

    fn tasks(&self) -> Vec<Row> {
        let k = &self.kinds;
        let carded = k.carded();
        let finished = k.completed.iter().filter(|(t, _)| !k.is_test_task(t));
        finished
            .map(|(task, at)| Row {
                id: task.clone(),
                at: *at,
                project: project_of(task),
                asked_you: carded.contains(task.as_str()),
                ..Row::default()
            })
            .collect()
    }

    /// A finished task with no change of its own: none names it, none is of an agent that held it,
    /// each of those had a folder and never work outside the default branch, and none leads
    /// others, whose task stands for more than one thing. Its title and link name no pull request:
    /// what a review found stands with the change. And one of them told how it ended.
    fn reports(&self, named: &BTreeMap<String, Vec<Pull>>) -> Vec<Row> {
        let k = &self.kinds;
        let mut holders: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (agent, tasks) in &k.held {
            for task in tasks {
                holders.entry(task).or_default().push(agent);
            }
        }
        let changed = |task: &str, by: &[&str]| {
            let issue = crate::state::issue_of(task);
            self.prs.iter().any(|((repo, _), p)| {
                p.task.as_deref() == Some(task)
                    || p.worker.as_deref().is_some_and(|w| by.contains(&w))
                    || issue.is_some_and(|(_, n)| {
                        crate::state::task_id(repo, n) == task
                            && p.title.as_deref().is_some_and(|t| names_number(t, n))
                    })
            })
        };
        let mut rows = self.tasks();
        rows.retain_mut(|row| {
            let Some(by) = holders.get(row.id.as_str()) else {
                return false;
            };
            let only_told = by.iter().all(|a| {
                k.built.get(*a) == Some(&false)
                    && !k.readied.contains(*a)
                    && !self.leads.contains(*a)
            });
            let names_one = named.get(&row.id).into_iter().flatten().any(|p| match p {
                Pull::Link => true,
                Pull::Number(repo, n) => self.prs.keys().any(|(known, pr)| {
                    let owner = known.strip_suffix(repo.as_str());
                    pr == n && owner.is_some_and(|o| o.is_empty() || o.ends_with('/'))
                }),
            });
            if !only_told || names_one || changed(&row.id, by) {
                return false;
            }
            let tells = || by.iter().filter_map(|a| k.tells.get(*a)).flatten();
            row.said_in = last_of(tells, row.at, &row.id).map(|t| t.id.clone());
            row.said_in.is_some()
        });
        rows
    }

    fn merged(&self, only_back: bool) -> Vec<Row> {
        let own = |(key, p): &(&(String, u64), &super::Pr)| {
            (!only_back || p.sent_back) && !self.kinds.is_test_pr(key)
        };
        let row = |((repo, n), p): (&(String, u64), &super::Pr)| {
            Some(Row {
                id: format!("{repo}#{n}"),
                at: p.merged?,
                project: Some(repo.rsplit('/').next().unwrap_or(repo).to_string()),
                text: p.title.clone(),
                ..Row::default()
            })
        };
        self.prs.iter().filter(own).filter_map(row).collect()
    }

    /// The ids of the `CHANGES` that sent this change back, in log order.
    pub fn sent_back_by(&self, repo: &str, pr: u64) -> Vec<String> {
        let of = self.prs.get(&(repo.to_ascii_lowercase(), pr));
        of.map(|p| p.changes.clone()).unwrap_or_default()
    }
}

/// The last `REPORT` told before the task ended, else the last `DONE`; or within some minutes
/// after it, when it names the task: some close the task a moment before they tell.
fn last_of<'a, I: Iterator<Item = &'a Tell>>(
    tells: impl Fn() -> I,
    ended: DateTime<Utc>,
    task: &str,
) -> Option<&'a Tell> {
    let of_it = |t: &&Tell| {
        let names = || super::kinds::task_of(&t.reference).as_deref() == Some(task);
        t.at <= ended || (t.at - ended < REPORT_AFTER && names())
    };
    let last = |is_report: bool| {
        let all = tells().filter(|t| t.is_report == is_report).filter(of_it);
        all.max_by_key(|t| t.at)
    };
    last(true).or_else(|| last(false))
}

fn folders(k: &Kinds) -> Vec<Row> {
    let row = |c: &super::kinds::Cleaned| Row {
        id: c.name.clone(),
        at: c.at,
        project: c
            .freed
            .repo
            .as_deref()
            .map(|r| r.rsplit('/').next().unwrap_or(r).to_string()),
        bytes: c.freed.bytes,
        ..Row::default()
    };
    k.cleaned.iter().map(row).collect()
}

fn settled(k: &Kinds) -> Vec<Row> {
    let rows = k.asks.iter().filter_map(|(id, ask)| {
        let s = ask.settled.as_ref()?;
        Some(Row {
            id: id.clone(),
            at: s.at,
            project: Some(ask.project.clone()),
            by: Some(short(&ask.by).to_string()),
            answered_by: Some(short(&s.by).to_string()),
            said_in: Some(s.answer.clone()),
            ..Row::default()
        })
    });
    rows.collect()
}

/// The words of the events `ids`, whole: what one press on "sent back" opens.
pub fn sent_back(
    ids: &[String],
    event: impl Fn(&str) -> Result<Option<Event>>,
) -> Result<Vec<SentBack>> {
    let mut all = Vec::new();
    for id in ids {
        if let Some(e) = event(id)?
            && let Some(text) = words(&e)
        {
            all.push(SentBack {
                at: e.ts,
                by: short(&e.actor.id).to_string(),
                text,
            });
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::kinds::tests::{LEAD, Log, ME, W, X};
    use super::*;

    fn names(log: &Log, days: Option<u64>, only: Option<List>) -> Names {
        let mut tally = Tally::default();
        log.events.iter().for_each(|e| tally.add(e));
        let (state, book) = Book::fold(&log.events);
        let now = "2026-03-12T12:00:00Z".parse().unwrap();
        let mut names = tally.names(
            Held::of(&state, Some(&book), &Table::load(None).unwrap()),
            now,
            days,
            only,
        );
        names.titles(&state);
        let event = |id: &str| Ok(log.events.iter().find(|e| e.id == id).cloned());
        names.fill(event).unwrap();
        names
    }

    /// Titles of the tasks and all they wrote, the largest first; a price only of a whole one.
    #[test]
    fn the_tasks_tokens_were_written_for_stand_by_how_many() {
        let mut log = Log::new();
        let mut used = |day: &str, task: Option<&str>, output: u64, billing: bool| {
            let mut model = json!({"model": "claude-opus-5", "input": 0, "cache_write": 0,
                "cache_read": 0, "output": output});
            if billing {
                model["billing"] = json!({});
            }
            let v = json!({"host": "h", "agent": W, "day": day, "models": [model]});
            let task: Vec<_> = task.map(|t| ("task", t)).into_iter().collect();
            log.with("host:h", "tokens.used", v, &task);
        };
        used("2026-03-01", Some("task:r/1"), 900, true);
        used("2026-03-11", Some("task:r/1"), 100, true);
        used("2026-03-12", Some("task:r/2"), 400, false);
        used("2026-03-12", Some("task:r/3"), 0, true);
        used("2026-03-12", None, 5000, true);
        let of = |days| {
            let list = names(&log, days, None).lists.remove(&List::Tokens).unwrap();
            let row = |r: &Row| (r.id.clone(), r.tokens.unwrap(), r.price.is_some());
            (list.n, list.rows.iter().map(row).collect::<Vec<_>>())
        };
        let (one, two) = ("task:r/1".to_string(), "task:r/2".to_string());
        assert_eq!(
            of(Some(7)),
            (2, vec![(two.clone(), 400, false), (one.clone(), 100, true)])
        );
        assert_eq!(of(None), (2, vec![(one, 1000, true), (two, 400, false)]));
    }

    fn spawned(log: &mut Log, agent: &str) {
        let v = json!({"name": "n", "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "b", "why": "w"});
        let asked = log.add(LEAD, "spawn.requested", v);
        let up = json!({"agent": agent, "ok": true, "worktree": format!("/w/{}", short(agent))});
        log.with("host:h", "spawn.result", up, &[("re", &asked)]);
    }

    fn told(log: &mut Log, by: &str, kind: &str, text: &str) -> String {
        let tell = json!({"to": LEAD, "kind": kind, "ref": "task:r/1", "text": text});
        log.add(by, "msg.sent", tell)
    }

    #[test]
    fn a_line_leaves_out_a_place_at_its_start_and_no_other() {
        for (text, said) in [
            ("Two\n  lines", Some("Two lines")),
            ("https://a.b/c. Then this", Some("Then this")),
            ("Pictures are here: /home/u/x.png, look", Some("look")),
            ("~/notes/a.md /tmp/b/c done", Some("done")),
            ("Read /tmp/b/c first", Some("Read /tmp/b/c first")),
            (
                "a/b is no path, nor is /b",
                Some("a/b is no path, nor is /b"),
            ),
            ("/tmp/only/this", None),
            (" ", None),
        ] {
            assert_eq!(line(text).as_deref(), said, "{text}");
        }
        let far = format!("{}: /tmp/a/b left", "x".repeat(80));
        assert_eq!(line(&far), Some(far.clone()));
        let long = line(&"é".repeat(400)).unwrap();
        assert_eq!(long.chars().count(), LINE + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn the_newest_three_of_a_list_and_all_at_the_press() {
        let mut log = Log::new();
        for n in 1..=5 {
            log.give(W, &format!("task:r/{n}"));
            log.task(&format!("task:r/{n}"), "completed");
        }
        let card = json!({"question": "?", "options": [], "reference": "o/r#5"});
        log.add(LEAD, "ask.raised", card);
        let short = &names(&log, Some(7), None).lists[&List::Tasks];
        assert_eq!((short.n, short.rows.len()), (5, NEWEST));
        let first = &short.rows[0];
        assert_eq!((first.id.as_str(), first.asked_you), ("task:r/5", true));
        assert_eq!(first.text.as_deref(), Some("t"));
        assert_eq!(first.project.as_deref(), Some("r"));
        let all = names(&log, Some(7), Some(List::Tasks));
        assert_eq!(all.lists.len(), 1);
        assert_eq!(all.lists[&List::Tasks].rows.len(), 5);
        assert_eq!(names(&log, Some(1), None).lists.get(&List::Tasks), None);
        assert_eq!(names(&log, None, None).lists[&List::Tasks].n, 5);
    }

    #[test]
    fn a_settled_question_has_its_words_and_both_names() {
        let mut log = Log::new();
        let ask =
            json!({"question": "See: /home/u/x Which one?", "options": [], "addressee": LEAD});
        let id = log.with(W, "ask.raised", ask, &[("task", "task:r/1")]);
        let answer = json!({"answer": "The first.", "msg": "01J"});
        log.with(LEAD, "ask.answered", answer, &[("re", &id)]);
        let row = &names(&log, Some(7), None).lists[&List::Settled].rows[0];
        assert_eq!(row.text.as_deref(), Some("Which one?"));
        assert_eq!(row.said.as_deref(), Some("The first."));
        assert_eq!(row.by.as_deref(), Some("worker"));
        assert_eq!(row.answered_by.as_deref(), Some("lead"));
    }

    #[test]
    fn only_a_product_choice_is_in_the_list_of_decisions() {
        let mut log = Log::new();
        for (rule, question) in [("product choice", "Blue?"), ("money", "Buy?")] {
            let card = json!({"question": question, "options": [], "rule": rule, "why": "w"});
            let id = log.add(LEAD, "ask.raised", card);
            let yes = json!({"answer": "yes", "msg": "01J"});
            log.with(ME, "ask.answered", yes, &[("re", &id)]);
        }
        let list = &names(&log, Some(7), None).lists[&List::Decisions];
        assert_eq!(list.n, 1);
        assert_eq!(list.rows[0].text.as_deref(), Some("Blue?"));
        assert_eq!(list.rows[0].said.as_deref(), Some("yes"));
    }

    /// The last report before the end, of a task no change belongs to: each thing that ties it to
    /// one takes it off the list.
    #[test]
    fn a_task_that_ended_with_a_report_and_no_change() {
        let ended = |of: &dyn Fn(&mut Log)| {
            let mut log = Log::new();
            spawned(&mut log, W);
            log.give(W, "task:r/1");
            told(&mut log, W, "REPORT", "Early.");
            told(&mut log, W, "REPORT", "It is slow at the start.");
            told(&mut log, W, "DONE", "Done.");
            of(&mut log);
            log.task("task:r/1", "completed");
            let said = names(&log, Some(7), None).lists.remove(&List::Reports);
            said.map(|l| l.rows[0].said.clone().unwrap())
        };
        assert_eq!(ended(&|_| {}).as_deref(), Some("It is slow at the start."));
        let ready = |log: &mut Log| log.sent_back(W, 7, 0);
        assert_eq!(ended(&ready), None, "its agent's change");
        let titled = |log: &mut Log| {
            let pr = json!({"repo": "o/r", "pr": 8, "state": "open", "title": "Faster (#1)"});
            log.add("host:h", "pr.state", pr);
        };
        assert_eq!(ended(&titled), None, "a change that names its issue");
        let worked = |log: &mut Log| {
            let tree = json!({"host": "h", "path": "/w/worker", "repo": "/r", "head": "a",
                "unpushed": 1, "dirty": 0, "files": [], "last_commit": "2026-03-01T00:00:00Z"});
            log.add("host:h", "worktree.state", tree);
        };
        assert_eq!(ended(&worked), None, "commits of its own");
        let second = |log: &mut Log| {
            let on = [("task", "task:r/1")];
            log.with(LEAD, "task.assigned", json!({"agent": X}), &on);
        };
        assert_eq!(
            ended(&second),
            None,
            "one that had no folder proves nothing"
        );
        let again = |log: &mut Log| {
            worked(log);
            spawned(log, W);
            told(log, W, "REPORT", "Back.");
        };
        assert_eq!(ended(&again), None, "commits from before its second start");
    }

    /// What a review found stands with the change; its task is still one finished.
    #[test]
    fn a_task_that_names_a_pull_request_is_no_report() {
        let listed = |title: &str, url: Option<&str>| {
            let mut log = Log::new();
            log.sent_back(X, 7, 1);
            spawned(&mut log, W);
            let on = [("task", "task:r/look")];
            let made = json!({"title": title, "url": url});
            log.with(LEAD, "task.created", made, &on);
            log.with(LEAD, "task.assigned", json!({"agent": W}), &on);
            told(&mut log, W, "REPORT", "Two faults.");
            log.task("task:r/look", "completed");
            let lists = names(&log, Some(7), None).lists;
            assert_eq!(lists[&List::Tasks].n, 1, "{title}");
            lists.contains_key(&List::Reports)
        };
        assert!(!listed("Review o/r#7", None));
        assert!(!listed("Second review of (O/r#7): faults", None));
        assert!(!listed("Third review of r#7", None), "its owner left out");
        assert!(listed("Trial of other#7", None), "another repository's");
        assert!(!listed("Look at https://git.example/a/b/pull/3.", None));
        assert!(!listed(
            "Look",
            Some("https://git.example/a/b/-/merge_requests/3")
        ));
        assert!(listed("Why is it slow? (#7)", None), "a number is an issue");
        assert!(listed("Trial of o/r#8", None), "no pull request it knows");
        assert!(listed("Look", Some("https://git.example/o/r/issues/7")));
    }

    #[test]
    fn a_report_told_a_moment_after_the_end_counts_when_it_names_the_task() {
        let mut log = Log::new();
        spawned(&mut log, W);
        log.give(W, "task:r/1");
        log.task("task:r/1", "completed");
        assert_eq!(names(&log, Some(7), None).lists.get(&List::Reports), None);
        told(&mut log, W, "REPORT", "Nothing to mend.");
        let list = &names(&log, Some(7), None).lists[&List::Reports];
        assert_eq!(list.rows[0].said.as_deref(), Some("Nothing to mend."));
    }

    #[test]
    fn a_folder_has_its_name_project_and_measured_size() {
        let mut log = Log::new();
        spawned(&mut log, W);
        let closed = json!({"agent": W, "ok": true, "outcome": "retired",
            "text": "retired /w/worker (freed 2.9 GB unshared measured=2928467968)"});
        log.add("host:h", "retire.result", closed);
        assert_eq!(names(&log, Some(7), None).lists.get(&List::Folders), None);
        let gone = json!({"host": "h", "path": "/w/worker"});
        log.add("host:h", "worktree.gone", gone);
        let row = &names(&log, Some(7), None).lists[&List::Folders].rows[0];
        assert_eq!(
            (row.id.as_str(), row.bytes),
            ("worker", Some(2_928_467_968))
        );
        assert_eq!(row.project.as_deref(), Some("r"));

        // Not measured, as on a Mac: no size, not a guess.
        spawned(&mut log, X);
        let closed = json!({"agent": X, "ok": true, "outcome": "retired",
            "text": "retired /w/other (freed 2.9 GB)"});
        log.add("host:h", "retire.result", closed);
        log.add(
            "host:h",
            "worktree.gone",
            json!({"host": "h", "path": "/w/other"}),
        );
        let row = &names(&log, Some(7), None).lists[&List::Folders].rows[0];
        assert_eq!((row.id.as_str(), row.bytes), ("other", None));
    }

    #[test]
    fn why_a_change_was_sent_back_is_the_whole_message_with_its_sender() {
        let mut log = Log::new();
        log.sent_back(W, 7, 2);
        // After the merge it sends nothing back.
        let late = json!({"to": W, "kind": "CHANGES", "ref": "o/r#7", "text": "late"});
        log.add(LEAD, "msg.sent", late);
        let mut tally = Tally::default();
        log.events.iter().for_each(|e| tally.add(e));
        let event = |id: &str| Ok(log.events.iter().find(|e| e.id == id).cloned());
        let why = sent_back(&tally.sent_back_by("O/r", 7), event).unwrap();
        assert_eq!(why.len(), 2);
        assert_eq!((why[0].by.as_str(), why[0].text.as_str()), ("lead", "x"));
        assert!(tally.sent_back_by("o/r", 8).is_empty());
    }

    /// The page shows both side by side: each list is as long as the number of `stats --did`.
    #[test]
    fn a_list_is_as_long_as_its_number() {
        let mut log = Log::new();
        spawned(&mut log, W);
        for n in 1..=3 {
            log.give(W, &format!("task:r/{n}"));
            log.settled(W, &format!("task:r/{n}"));
            log.task(&format!("task:r/{n}"), "completed");
        }
        for (rule, on) in [
            ("product choice", "task:r/1"),
            ("product choice", "task:r/9"),
            ("money", "task:r/2"),
        ] {
            let card = json!({"question": "?", "options": [], "rule": rule, "why": "w"});
            let id = log.with(LEAD, "ask.raised", card, &[("task", on)]);
            let yes = json!({"answer": "yes", "msg": "01J"});
            log.with(ME, "ask.answered", yes, &[("re", &id)]);
        }
        let closed = json!({"agent": W, "ok": true, "outcome": "retired", "text": ""});
        log.add("host:h", "retire.result", closed);
        let gone = json!({"host": "h", "path": "/w/worker"});
        log.add("host:h", "worktree.gone", gone);
        for goal in ["goal:a", "goal:b", "goal:c", "goal:d"] {
            let made = json!({"goal": goal, "project": "p", "text": "Faster"});
            log.add(ME, "goal.created", made);
        }
        for (goal, outcome) in [("goal:a", "reached"), ("goal:b", "dropped")] {
            let v = json!({"goal": goal, "outcome": outcome, "why": "w"});
            log.add(ME, "goal.closed", v);
        }
        log.sent_back(X, 7, 2);
        log.merged(8);
        let report = log.report();
        let p = &report.periods[0];
        let all = names(&log, Some(7), Some(List::Tasks)).lists;
        let alone = all[&List::Tasks].rows.iter().filter(|r| !r.asked_you);
        assert_eq!((alone.count() as u64, p.without_card), (1, 1));
        let lists = names(&log, Some(7), None).lists;
        for (list, number, is) in [
            (List::Tasks, p.tasks, 3),
            (List::Settled, p.settled.all, 3),
            (List::Folders, p.folders, 1),
            (List::SentBack, p.sent_back.all, 1),
            (List::Changes, p.merged.unwrap(), 2),
            (List::Decisions, p.decisions.unwrap().product, 2),
            (List::GoalsReached, p.goals_reached, 1),
            (List::GoalsOpen, report.goals_open, 2),
        ] {
            let n = lists.get(&list).map(|l| l.n);
            assert_eq!((n, number), (Some(is), is), "{list:?}");
        }
    }
}
