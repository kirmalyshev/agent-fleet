//! The rows the Stats page draws (#2573), a square each: the changes that went in, the questions
//! to the operator, each task's time to its first change, and the tokens. Read off what `Tally`
//! and `State` already hold. Unlike `Report`, it carries titles and question texts, so the page
//! never stores it. What nothing says stays absent: a team, a title, a text is never guessed.

use std::collections::BTreeMap;

use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use super::{OTHERS, Tally};
use crate::agent_id::short;
use crate::prices::{Cost, Table};
use crate::state::State;

/// The days a request that names none gets, and the most one gets.
pub const DAYS: u64 = 7;
pub const DAYS_MOST: u64 = 31;
/// The most rows of one list; the newest are kept, and `Field::left_out` says how many are not.
pub const ROWS_MOST: usize = 5000;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field {
    /// The first and the last day, UTC.
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// The first day the log counts each list from; absent where it has none.
    pub since: Since,
    /// Oldest first, as the lists below.
    pub changes: Vec<Change>,
    pub questions: Vec<Question>,
    /// A task whose first change went in during these days; the longest wait first.
    pub firsts: Vec<First>,
    pub tokens: Tokens,
    /// Rows a list does not hold because it reached `ROWS_MOST`; empty when all are there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub left_out: BTreeMap<String, u64>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Since {
    pub changes: Option<NaiveDate>,
    pub questions: Option<NaiveDate>,
    pub tokens: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// `owner/repo`, in lower case.
    pub repo: String,
    pub pr: u64,
    /// When it went in.
    pub at: DateTime<Utc>,
    /// The change's own title, as its forge gave it; absent where no `pr.state` said one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Its task's title, not the change's; absent unless the `READY` sender held exactly one
    /// task then, and that task has a title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    /// The lead of the agent that told `READY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    pub sent_back: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub at: DateTime<Utc>,
    pub by: String,
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Only while the Inbox still shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct First {
    pub task: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// From the task's creation to its first change going in.
    pub minutes: u64,
}

/// Output tokens with their list price, in the words `stats --tokens` uses.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spent {
    pub output: u64,
    /// Absent while nothing of the period can be priced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub total: Spent,
    /// The squares: output by day, team and project.
    pub cells: Vec<Cell>,
    /// Largest output first, as `projects`.
    pub teams: Vec<Split>,
    pub projects: Vec<Split>,
    /// The list price of a million output tokens of each model above that the table has.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rates: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    pub day: NaiveDate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub output: u64,
}

/// What one team or project spent, and on which models.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Split {
    /// Absent: what has no team, or no project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub spent: Spent,
    pub models: Vec<Model>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub model: String,
    #[serde(flatten)]
    pub spent: Spent,
}

/// Output and its price, added up.
#[derive(Default)]
struct Sum {
    output: u64,
    cost: Cost,
}

impl Sum {
    fn spent(&self, priced: bool) -> Spent {
        Spent {
            output: self.output,
            price: priced.then(|| self.cost.words(false)),
        }
    }
}

type ByModel = BTreeMap<Option<String>, BTreeMap<String, Sum>>;

fn splits(by: ByModel, priced: bool) -> Vec<Split> {
    let mut out: Vec<Split> = by
        .into_iter()
        .map(|(name, models)| {
            let mut all = Sum::default();
            for s in models.values() {
                all.output = all.output.saturating_add(s.output);
                all.cost.merge(&s.cost);
            }
            let mut models: Vec<Model> = models
                .into_iter()
                .map(|(model, s)| Model {
                    model,
                    spent: s.spent(priced),
                })
                .collect();
            models.sort_by_key(|m| std::cmp::Reverse(m.spent.output));
            Split {
                name,
                spent: all.spent(priced),
                models,
            }
        })
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.spent.output));
    out
}

/// Keeps the last `ROWS_MOST`, and says how many went.
fn cap<T>(rows: &mut Vec<T>, name: &str, left_out: &mut BTreeMap<String, u64>) {
    if let Some(over) = rows.len().checked_sub(ROWS_MOST).filter(|n| *n > 0) {
        rows.drain(..over);
        left_out.insert(name.into(), over as u64);
    }
}

impl Tally {
    /// The team of `agent`: the lead it counts under. `None` for one under no lead, and for a
    /// pane nothing named.
    fn team(&self, agent: &str) -> Option<String> {
        let lead = short(self.counted_under(agent));
        let pane = lead
            .strip_prefix('w')
            .and_then(|r| r.split_once(":p"))
            .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        (lead != OTHERS && !pane).then(|| lead.to_string())
    }

    pub fn field(&self, state: &State, prices: &Table, now: DateTime<Utc>, days: u64) -> Field {
        let to = now.date_naive();
        let days = days.clamp(1, DAYS_MOST);
        let from = to
            .checked_sub_days(Days::new(days - 1))
            .unwrap_or(NaiveDate::MIN);
        let within = |at: DateTime<Utc>| (from..=to).contains(&at.date_naive());
        // A task still titled with its id has no title.
        let title = |id: &str| {
            let t = state.tasks.get(id)?;
            (t.title != id).then(|| t.title.clone())
        };

        let mut changes: Vec<Change> = self
            .prs
            .iter()
            .filter_map(|((repo, pr), p)| {
                let at = p.merged.filter(|at| within(*at))?;
                Some(Change {
                    repo: repo.clone(),
                    pr: *pr,
                    at,
                    title: p.title.clone(),
                    task_title: p.task.as_deref().and_then(title),
                    team: p.worker.as_deref().and_then(|a| self.team(a)),
                    sent_back: p.sent_back,
                })
            })
            .collect();
        changes.sort_by_key(|c| c.at);

        // Not all of `state.asks`: one passed on to another card, or answered by an agent, is no
        // longer the Inbox's.
        let listed: BTreeMap<String, String> = state
            .inbox()
            .into_iter()
            .map(|i| (i.id, i.ask.question))
            .collect();
        let mut questions: Vec<Question> = self
            .cards
            .iter()
            .filter(|q| within(q.at))
            .map(|q| Question {
                id: q.id.clone(),
                at: q.at,
                by: short(&q.by).to_string(),
                project: q.project.clone(),
                team: self.team(&q.by),
                text: listed.get(&q.id).cloned(),
            })
            .collect();
        questions.sort_by_key(|q| q.at);

        let mut first: BTreeMap<&str, (DateTime<Utc>, Option<&str>)> = BTreeMap::new();
        for p in self.prs.values() {
            if let (Some(task), Some(at)) = (p.task.as_deref(), p.merged) {
                let seen = first.entry(task).or_insert((at, p.worker.as_deref()));
                if at < seen.0 {
                    *seen = (at, p.worker.as_deref());
                }
            }
        }
        let mut firsts: Vec<First> = first
            .into_iter()
            .filter_map(|(task, (at, worker))| {
                let created = self.created.get(task).filter(|c| **c <= at)?;
                within(at).then(|| First {
                    task: task.to_string(),
                    title: title(task).unwrap_or_else(|| task.to_string()),
                    url: state.tasks.get(task).and_then(|t| t.url.clone()),
                    team: worker.and_then(|a| self.team(a)),
                    minutes: (at - *created).num_minutes() as u64,
                })
            })
            .collect();
        // Shortest first, so that the cap drops the shortest.
        firsts.sort_by_key(|f| f.minutes);

        let mut left_out = BTreeMap::new();
        cap(&mut changes, "changes", &mut left_out);
        cap(&mut questions, "questions", &mut left_out);
        cap(&mut firsts, "firsts", &mut left_out);
        firsts.reverse();

        Field {
            from,
            to,
            since: Since {
                changes: self
                    .prs
                    .values()
                    .filter_map(|p| p.merged)
                    .min()
                    .map(|at| at.date_naive()),
                questions: self
                    .cards
                    .iter()
                    .map(|q| q.at)
                    .min()
                    .map(|at| at.date_naive()),
                tokens: state.tokens.days.keys().next().copied(),
            },
            changes,
            questions,
            firsts,
            tokens: self.tokens(state, prices, from, to),
            left_out,
        }
    }

    fn tokens(&self, state: &State, prices: &Table, from: NaiveDate, to: NaiveDate) -> Tokens {
        let entries = || state.tokens.days.range(from..=to);
        // As in `stats --tokens`: no price before a writer said what one needs.
        let priced = entries().any(|(_, e)| {
            e.iter()
                .any(|e| e.models.iter().any(|c| c.billing.is_some()))
        });
        let mut total = Sum::default();
        let mut cells: BTreeMap<(NaiveDate, Option<String>, Option<String>), u64> = BTreeMap::new();
        let (mut teams, mut projects) = (ByModel::new(), ByModel::new());
        let mut teamed: BTreeMap<&str, Option<String>> = BTreeMap::new();
        for (&day, rows) in entries() {
            for row in rows {
                let team = teamed
                    .entry(&row.agent)
                    .or_insert_with(|| self.team(&row.agent))
                    .clone();
                let project = row
                    .task
                    .as_deref()
                    .map(|t| crate::state::task_project(t).to_string());
                for c in &row.models {
                    let output = c.output.unwrap_or(0);
                    let mut cost = Cost::default();
                    cost.add(c, prices);
                    let cell = cells
                        .entry((day, team.clone(), project.clone()))
                        .or_default();
                    *cell = cell.saturating_add(output);
                    for sum in [
                        &mut total,
                        teams
                            .entry(team.clone())
                            .or_default()
                            .entry(c.model.clone())
                            .or_default(),
                        projects
                            .entry(project.clone())
                            .or_default()
                            .entry(c.model.clone())
                            .or_default(),
                    ] {
                        sum.output = sum.output.saturating_add(output);
                        sum.cost.merge(&cost);
                    }
                }
            }
        }
        let rates = teams
            .values()
            .flat_map(|models| models.keys())
            .filter_map(|m| Some((m.clone(), prices.output_rate(m)?)))
            .collect();
        Tokens {
            rates,
            total: total.spent(priced),
            cells: cells
                .into_iter()
                .map(|((day, team, project), output)| Cell {
                    day,
                    team,
                    project,
                    output,
                })
                .collect(),
            teams: splits(teams, priced),
            projects: splits(projects, priced),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::event::Event;

    const LEAD: &str = "agent:h/s/lead";
    const WORKER: &str = "agent:h/s/worker";
    const ALONE: &str = "agent:h/s/w1:p1";

    fn event(
        n: u32,
        day: u32,
        actor: &str,
        kind: &str,
        task: Option<&str>,
        data: serde_json::Value,
    ) -> Event {
        let mut v = json!({
            "id": format!("01J{n:023}"), "v": 1, "ts": format!("2026-03-{day:02}T10:{n:02}:00Z"),
            "actor": {"kind": if actor.starts_with("host:") { "host" } else { "agent" }, "id": actor},
            "project": "p", "type": kind, "data": data,
        });
        if let Some(task) = task {
            v["task"] = task.into();
        }
        serde_json::from_value(v).unwrap()
    }

    fn field(events: &[Event]) -> Field {
        let (mut tally, mut state) = (Tally::default(), State::default());
        for e in events {
            tally.add(e);
            state.apply(e);
        }
        let now = "2026-03-09T12:00:00Z".parse().unwrap();
        tally.field(&state, &Table::load(None).unwrap(), now, DAYS)
    }

    /// A change has its task's title and its worker's lead; where the log names neither, both
    /// stay absent. A question keeps its text while the state holds it.
    #[test]
    fn a_row_says_only_what_the_log_says() {
        let role = |n, agent: &str, lead: Option<&str>, level: &str| {
            event(
                n,
                2,
                "host:h",
                "agent.role",
                None,
                json!({"agent": agent, "level": level, "lead": lead}),
            )
        };
        let ready = |n, day, from: &str, pr: u32| {
            event(
                n,
                day,
                from,
                "msg.sent",
                None,
                json!({"to": LEAD, "kind": "READY", "ref": format!("o/r#{pr}"), "text": "ready"}),
            )
        };
        let merged = |n, day, pr: u32| {
            event(
                n,
                day,
                "host:h",
                "pr.state",
                None,
                json!({"repo": "o/r", "pr": pr, "state": "merged"}),
            )
        };
        let got = field(&[
            role(1, LEAD, None, "implementation-lead"),
            role(2, WORKER, Some(LEAD), "implementer"),
            event(
                3,
                3,
                WORKER,
                "task.created",
                Some("task:p/1"),
                json!({"title": "one"}),
            ),
            event(
                4,
                3,
                LEAD,
                "task.assigned",
                Some("task:p/1"),
                json!({"agent": WORKER}),
            ),
            ready(5, 3, WORKER, 1),
            merged(6, 4, 1),
            ready(7, 4, ALONE, 2),
            merged(8, 4, 2),
            // Before the period.
            merged(9, 1, 3),
            event(
                10,
                5,
                WORKER,
                "ask.raised",
                None,
                json!({"question": "which?", "options": []}),
            ),
        ]);
        let rows: Vec<_> = got
            .changes
            .iter()
            .map(|c| (c.pr, c.task_title.as_deref(), c.team.as_deref()))
            .collect();
        assert_eq!(rows, [(1, Some("one"), Some("lead")), (2, None, None)]);
        let q = &got.questions[0];
        assert_eq!(
            (q.text.as_deref(), q.team.as_deref()),
            (Some("which?"), Some("lead"))
        );
        let first = &got.firsts[0];
        assert_eq!((first.title.as_str(), first.minutes), ("one", 24 * 60 + 3));
        assert_eq!(got.firsts.len(), 1);
        assert!(got.left_out.is_empty());
    }

    /// The task is named only where its worker held exactly one at the `READY`.
    #[test]
    fn a_change_of_an_agent_with_two_tasks_has_no_title() {
        let task = |n, id: &str| {
            event(
                n,
                3,
                LEAD,
                "task.assigned",
                Some(id),
                json!({"agent": WORKER}),
            )
        };
        let made = |n, id: &str, title: &str| {
            event(
                n,
                3,
                LEAD,
                "task.created",
                Some(id),
                json!({"title": title}),
            )
        };
        let ready = |n, pr: u32| {
            event(
                n,
                4,
                WORKER,
                "msg.sent",
                None,
                json!({"to": LEAD, "kind": "READY", "ref": format!("o/r#{pr}"), "text": "ready"}),
            )
        };
        let merged = |n, pr: u32| {
            event(
                n,
                5,
                "host:h",
                "pr.state",
                None,
                json!({"repo": "o/r", "pr": pr, "state": "merged"}),
            )
        };
        let got = field(&[
            made(1, "task:p/1", "one"),
            made(2, "task:p/2", "two"),
            task(3, "task:p/1"),
            task(4, "task:p/2"),
            ready(5, 1),
            event(
                6,
                4,
                WORKER,
                "task.state",
                Some("task:p/1"),
                json!({"state": "completed"}),
            ),
            ready(7, 2),
            merged(8, 1),
            merged(9, 2),
        ]);
        let titles: Vec<_> = got
            .changes
            .iter()
            .map(|c| c.task_title.as_deref())
            .collect();
        assert_eq!(titles, [None, Some("two")]);
        assert_eq!(got.firsts.len(), 1);
        assert_eq!(got.firsts[0].title, "two");
    }

    /// The change's own title is what a `pr.state` said, cleaned; one without it, from a writer
    /// that knows none, takes nothing back.
    #[test]
    fn a_change_has_the_title_its_forge_gave() {
        let seen = |n, data: serde_json::Value| event(n, 4, "host:h", "pr.state", None, data);
        let old = json!({"repo": "o/r", "pr": 1, "state": "merged"});
        let got = field(&[
            seen(
                1,
                json!({"repo": "o/r", "pr": 1, "state": "open", "title": "add\nsearch\u{202e}"}),
            ),
            seen(2, old),
            seen(
                3,
                json!({"repo": "o/r", "pr": 2, "state": "merged", "title": " \u{202e}\n"}),
            ),
        ]);
        assert_eq!(got.changes[0].title.as_deref(), Some("add search"));
        assert_eq!(got.changes[1].title, None);
    }

    /// One asked again in place of another is one question, and a text is given only for what
    /// the Inbox lists: the state also holds one of an agent with no declared role, which is the
    /// coordinator's while one is up (#2714).
    #[test]
    fn a_question_is_one_square_with_the_inboxs_words() {
        let ask = |n, text: &str| {
            event(
                n,
                4,
                WORKER,
                "ask.raised",
                None,
                json!({"question": text, "options": []}),
            )
        };
        let mut back = event(
            3,
            4,
            WORKER,
            "ask.withdrawn",
            None,
            json!({"reason": "replaced by a clearer one"}),
        );
        back.re = Some(format!("01J{:023}", 1));
        let root = "agent:h/s/root";
        let up = json!({"agent": root, "host": "h", "state": "idle"});
        let role = json!({"agent": root, "level": "root-coordinator"});
        let got = field(&[
            event(4, 3, "host:h", "agent.up", None, up),
            event(5, 3, "host:h", "agent.role", None, role),
            ask(1, "which?"),
            ask(2, "which of the two?"),
            back,
        ]);
        let texts: Vec<_> = got.questions.iter().map(|q| q.text.as_deref()).collect();
        assert_eq!(texts, [None]);
    }

    #[test]
    fn a_full_list_keeps_the_newest_and_says_how_many_went() {
        let mut rows: Vec<usize> = (0..ROWS_MOST + 2).collect();
        let mut left_out = BTreeMap::new();
        cap(&mut rows, "changes", &mut left_out);
        assert_eq!((rows.len(), rows[0]), (ROWS_MOST, 2));
        assert_eq!(left_out["changes"], 2);
    }
}
