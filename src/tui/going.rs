//! From a row to what belongs to it, by the same four keys on every tab and in an open question:
//! `g` its goal, `p` its pane, `t` its task, `o` the same thing on the board. `Esc` goes back,
//! one step for each.

use super::*;

/// What only the board can answer yet.
pub(super) const ANSWER_THERE: &str = "Answer it on the board: o";

/// Where one was before a step: `Esc` leads there.
pub(super) struct Place {
    tab: Tab,
    chosen: Option<String>,
    of: Option<String>,
    question: Option<question::Left>,
}

/// What belongs to a row.
struct Belongs {
    /// What the row is, in a sentence: "This question has no goal."
    what: &'static str,
    goal: Option<String>,
    /// Who asked, leads, holds it or works there. More than one: none is guessed.
    agents: Vec<String>,
    task: Option<String>,
    /// Its place on the board, after the `#`.
    board: String,
}

/// A part of the address that is read back whole.
fn encoded(part: &str) -> String {
    (part.bytes())
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

pub(super) fn goal_of_task(s: &State, task: Option<&str>) -> Option<String> {
    s.goal_of(s.tasks.get(task?)?).map(str::to_string)
}

/// The open task an agent has.
fn task_of(s: &State, agent: &str) -> Option<String> {
    let has = |t: &crate::state::Task| t.owner() == Some(agent) && !t.state().is_terminal();
    let found = s.tasks.iter().find(|(_, t)| has(t));
    found.map(|(id, _)| id.clone())
}

/// The agents that work in the tree `dir` is in.
fn agents_in(s: &State, host: &str, dir: &str) -> Vec<String> {
    let holds = |path: &str| dir == path || dir.starts_with(&format!("{path}/"));
    let there = |a: &crate::state::Agent| {
        worktree_of(s, a).is_some_and(|(_, w)| w.state.host == host && holds(&w.state.path))
    };
    let all = s.agents.iter().filter(|(_, a)| there(a));
    all.map(|(id, _)| id.clone()).collect()
}

/// An agent's task, and the goal of it or the one it leads.
fn with_agents(app: &App, what: &'static str, agents: Vec<String>, board: String) -> Belongs {
    let s = &app.state;
    let one = match &agents[..] {
        [one] => Some(one.as_str()),
        _ => None,
    };
    let task = one.and_then(|a| task_of(s, a));
    let leads = |g: &&GoalRow| one.is_some() && g.lead.agent() == one;
    let goal = goal_of_task(s, task.as_deref())
        .or_else(|| app.goals.rows.iter().find(leads).map(|g| g.id.clone()));
    Belongs {
        what,
        goal,
        agents,
        task,
        board,
    }
}

fn of_question(s: &State, i: &crate::state::InboxItem) -> Belongs {
    let asker = Some(s.running_now(&i.ask.by)).filter(|by| by.starts_with("agent:"));
    Belongs {
        what: "question",
        goal: goal_of_task(s, i.ask.task.as_deref()),
        agents: asker.into_iter().collect(),
        task: i.ask.task.clone(),
        board: format!("inbox/{}", encoded(&i.id)),
    }
}

fn of_goal(app: &App, goal: &str) -> Belongs {
    let row = app.goals.rows.iter().find(|g| g.id == goal);
    let lead = row.and_then(|g| g.lead.agent()).map(str::to_string);
    Belongs {
        what: "goal",
        goal: Some(goal.into()),
        agents: lead.into_iter().collect(),
        task: None,
        board: format!("goals/{goal}"),
    }
}

/// What belongs to the row of `tab` about `id`.
fn of_row(app: &App, tab: Tab, id: &str) -> Option<Belongs> {
    use crate::event::Level;
    let s = &app.state;
    Some(match tab {
        Tab::Inbox => match entries(app).into_iter().find(|e| e.id() == id)? {
            Entry::Question(i) => of_question(s, &i),
            Entry::Goal(g) => of_goal(app, &g.goal),
            Entry::Proposal(p) => Belongs {
                what: "proposal",
                goal: None,
                agents: vec![s.running_now(&p.by)],
                task: None,
                board: "inbox".into(),
            },
        },
        Tab::Goals => of_goal(app, id),
        Tab::Agents | Tab::Usage => {
            // The board's Panes has the coordinator and the leads.
            let board = match s.roles.get(id).map(|r| r.level) {
                Some(Level::RootCoordinator) => "panes/coordinator".into(),
                Some(Level::DomainLead) => format!("panes/{}", encoded(id)),
                _ => "agents".into(),
            };
            with_agents(app, "agent", vec![id.into()], board)
        }
        Tab::Tasks => {
            let t = s.tasks.get(id)?;
            Belongs {
                what: "task",
                goal: goal_of_task(s, Some(id)),
                agents: t.owner().map(str::to_string).into_iter().collect(),
                task: Some(id.into()),
                board: format!("tasks/q={}", encoded(id)),
            }
        }
        Tab::Rules => Belongs {
            what: "project",
            goal: None,
            agents: app.rules.lead_of(id).into_iter().collect(),
            task: None,
            board: format!("rules/{}", encoded(id)),
        },
        Tab::Worktrees => {
            let agents = match s.worktrees.get(id) {
                Some(w) => agents_in(s, &w.state.host, &w.state.path),
                None => vec![],
            };
            with_agents(app, "worktree", agents, "worktrees".into())
        }
        Tab::Resources => {
            let holder = s.resources.get(id).and_then(|r| {
                let h = r.holder.as_ref()?;
                let there = s.agents.iter().filter(|(_, a)| a.host == r.host);
                let its = there.filter(|(id, a)| s.charges(id, a, h));
                Some(its.map(|(id, _)| id.clone()).collect())
            });
            let agents = holder.unwrap_or_default();
            with_agents(app, "resource", agents, "resources".into())
        }
        Tab::Flow => {
            let author = (flow_rows(app).into_iter())
                .find(|(p, w)| flow_id(p, w) == id)
                .and_then(|(_, w)| w.author.as_deref());
            let author = author.map(|a| s.running_now(a));
            let agents = author.into_iter().collect();
            with_agents(app, "pull request", agents, "flow".into())
        }
        Tab::Findings => {
            let found = app.found.get(app.at())?;
            let board = "findings".into();
            match about(app, found).and_then(|(tab, id)| of_row(app, tab, &id)) {
                Some(b) => Belongs {
                    what: "finding",
                    board,
                    ..b
                },
                None => with_agents(app, "finding", vec![], board),
            }
        }
        Tab::Machines => with_agents(app, "machine", vec![], "hosts".into()),
    })
}

fn belongs(app: &App) -> Option<Belongs> {
    match &app.open {
        Some(o) => Some(of_question(&app.state, &o.item)),
        None => of_row(app, app.tab, &app.chosen()?),
    }
}

/// Whether the footer offers `g` and `p` here: only where they lead somewhere.
pub(super) fn offers(app: &App) -> (bool, bool) {
    let Some(b) = belongs(app) else {
        return (false, false);
    };
    let goal = (b.goal).is_some_and(|id| app.goals.rows.iter().any(|g| g.id == id));
    let pane = matches!(&b.agents[..], [one] if app.state.agents.contains_key(one));
    (goal, pane)
}

/// Whether `code` is one of the four, where it is no letter of a typed answer.
pub(super) fn is_going(app: &App, code: KeyCode) -> bool {
    matches!(code, KeyCode::Char('g' | 'p' | 't' | 'o')) && question::at_rest(app)
}

impl App {
    /// Goes to `tab`, on the row about `id` or the first one, with the rows of the goal `of`
    /// alone. An open question waits where it is, its words with it.
    pub(super) fn go(&mut self, tab: Tab, id: Option<&str>, of: Option<String>) {
        let place = Place {
            tab: self.tab,
            chosen: self.chosen(),
            of: self.of.clone(),
            question: question::leave(self),
        };
        self.back.push(place);
        self.show_all();
        self.tab = tab;
        self.of = of;
        self.note = None;
        match id {
            Some(id) => {
                self.choose(tab, id);
            }
            None => {
                let first = (self.rows() > 0).then_some(0);
                self.tables[tab as usize].select(first);
            }
        }
    }

    /// One step back. `false`: there is none.
    pub(super) fn back(&mut self) -> bool {
        let Some(p) = self.back.pop() else {
            return false;
        };
        self.show_all();
        self.tab = p.tab;
        self.of = p.of;
        self.note = None;
        self.keep([(p.tab, p.chosen)]);
        if let Some(q) = p.question {
            question::again(self, q);
        }
        true
    }

    /// Another tab by its number or the arrows: there is nothing to go back to from it.
    pub(super) fn turn(&mut self, tab: Tab) {
        self.back.clear();
        self.show_all();
        self.tab = tab;
    }

    /// All rows of the tab again, not of one goal alone, and the choice where it was.
    pub(super) fn show_all(&mut self) {
        let chosen = self.chosen();
        if self.of.take().is_some() {
            self.keep([(self.tab, chosen)]);
        }
    }
}

/// `g`, `p`, `t` or `o` on the chosen row or the open question.
pub(super) async fn going(app: &mut App, c: char, fleet: &impl Fleet) {
    let Some(b) = belongs(app) else {
        return app.say("Nothing is chosen here.");
    };
    let what = b.what;
    match c {
        // The four lead to other things, never to the row itself.
        'g' if app.tab == Tab::Goals => app.say("This is the goal."),
        't' if app.tab == Tab::Tasks => app.say("This is the task."),
        'g' if what == "project" => app.say("The goals of a project are in 2 Goals."),
        't' if what == "project" => app.say("The tasks of a project are in 4 Tasks."),
        'o' => open_on_board(
            app,
            &format!("{}/#{}", fleet.hub().await.trim_end_matches('/'), b.board),
            fleet,
        ),
        't' if what == "goal" => app.go(Tab::Tasks, None, b.goal),
        _ if b.agents.len() > 1 && what != "question" => {
            let names: Vec<&str> = b.agents.iter().map(|a| short(a)).collect();
            app.say(format!(
                "{} agents are at this {what}: {}. Choose one under Agents.",
                names.len(),
                names.join(", ")
            ));
        }
        'g' => match b.goal {
            None => app.say(format!("This {what} has no goal.")),
            Some(goal) if app.goals.rows.iter().any(|g| g.id == goal) => {
                app.go(Tab::Goals, Some(&goal), None)
            }
            Some(_) => app.say(format!("The goal of this {what} has ended.")),
        },
        't' => match b.task.and_then(|id| Some((app.state.tasks.get(&id)?, id))) {
            None => app.say(format!("This {what} has no task.")),
            Some((t, _)) if t.state().is_terminal() => {
                let ended = format!("Its task has ended: {}", t.title);
                app.say(ended);
            }
            Some((_, id)) => app.go(Tab::Tasks, Some(&id), None),
        },
        _ => {
            let Some(id) = b.agents.first() else {
                return app.say(match what {
                    "goal" => "Nobody leads this goal, so it has no pane.".into(),
                    what => format!("This {what} has no pane."),
                });
            };
            let msg = match app.state.agents.get(id) {
                Some(a) => focus(fleet, id, &a.host, a.pane.as_deref()).await,
                None => format!("{} is not up, so it has no pane.", short(id)),
            };
            app.say(msg);
        }
    }
}

/// How long an address to type or copy stays on the screen.
const READ: Duration = Duration::from_secs(60);

/// The plain address, never with a sign-in in it: it stands in a browser's history.
fn open_on_board(app: &mut App, address: &str, fleet: &impl Fleet) {
    match fleet.open_page(address) {
        Some(opened) => {
            app.say_for(format!("Opening {address}"), Duration::from_secs(6));
            app.opening = Some((address.into(), opened));
        }
        None => app.say_for(
            format!("No browser opens here. The address: {address}"),
            READ,
        ),
    }
}

/// Whether the browser took the page, once that is known.
pub(super) fn opened(app: &mut App) {
    let Some((address, got)) = &app.opening else {
        return;
    };
    let failed = match got.try_recv() {
        Err(mpsc::TryRecvError::Empty) => return,
        Ok(true) => None,
        Ok(false) | Err(mpsc::TryRecvError::Disconnected) => Some(address.clone()),
    };
    app.opening = None;
    if let Some(address) = failed {
        app.say_for(format!("No browser took it. The address: {address}"), READ);
    }
}
