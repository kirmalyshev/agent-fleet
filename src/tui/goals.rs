//! The goals: who leads each, how far it is and whether it moves; and what a goal itself asks of
//! the person. Every number and mark is the state's own (`state::goals::marks`), as on the board.

use super::*;
use crate::state::{Asked, GoalPhase, NoLead, OPERATOR, Said, TaskRow};

/// Who answers for a goal.
#[derive(Clone, PartialEq)]
pub(super) enum Lead {
    /// Nobody said yes to the goal yet.
    New,
    Nobody,
    Gone(String, Option<DateTime<Utc>>),
    Is(String),
}

impl Lead {
    pub(super) fn agent(&self) -> Option<&str> {
        match self {
            Lead::Is(agent) | Lead::Gone(agent, _) => Some(agent),
            Lead::New | Lead::Nobody => None,
        }
    }

    fn word(&self, now: DateTime<Utc>) -> String {
        match self {
            Lead::New => "new goal".into(),
            Lead::Nobody => "nobody".into(),
            Lead::Gone(_, Some(since)) => format!("gone for {}", age(now, *since)),
            Lead::Gone(..) => "gone".into(),
            Lead::Is(agent) => short(agent).into(),
        }
    }

    fn style(&self) -> Style {
        match self {
            Lead::Nobody | Lead::Gone(..) => waits(),
            _ => Style::new(),
        }
    }
}

/// One goal of the list.
pub(super) struct GoalRow {
    pub(super) id: String,
    pub(super) project: String,
    pub(super) text: String,
    pub(super) known: Option<String>,
    pub(super) lead: Lead,
    pub(super) done: usize,
    pub(super) all: usize,
    pub(super) in_work: usize,
    pub(super) not_started: usize,
    /// The titles of the tasks that are blocked.
    pub(super) blocked: Vec<String>,
    pub(super) moved: DateTime<Utc>,
    pub(super) does_not_move: bool,
    pub(super) waits: usize,
    pub(super) said: Option<Said>,
}

/// What a goal itself asks of the person.
enum Wants {
    /// Its lead calls it reached, for these reasons.
    Close(Vec<String>),
    /// New words, and why.
    Change(String, String),
    Wait(String, Option<String>),
    /// Nobody said yes to it yet.
    Start,
}

pub(super) struct GoalAsk {
    /// Of the row: a goal can ask for more than one thing.
    pub(super) id: String,
    pub(super) goal: String,
    text: String,
    known: Option<String>,
    wants: Wants,
    /// Who asks; for a wait, the goal's lead.
    by: Option<String>,
    since: DateTime<Utc>,
}

/// What a refresh works out of the state, once: the tasks and questions are many.
#[derive(Default)]
pub(super) struct Goals {
    pub(super) rows: Vec<GoalRow>,
    pub(super) asks: Vec<GoalAsk>,
    /// The work agents propose, as many as the Inbox shows.
    pub(super) proposals: Vec<Suggestion>,
    /// The projects the board lists, in its order.
    pub(super) projects: Vec<String>,
    /// The leads that are up.
    pub(super) leads: Vec<String>,
    /// The number of the Inbox, the board's too.
    pub(super) waits: usize,
}

pub(super) fn goals_of(s: &State, now: DateTime<Utc>) -> Goals {
    let mut rows = Vec::new();
    let mut asks = Vec::new();
    for (id, g) in s.goals.iter().filter(|(_, g)| !g.phase().ended()) {
        let marks = s.goal_marks(id, now);
        let waits = s.goal_waits_for_operator(id);
        let lead = match (g.phase(), g.answers().lead().map(|l| s.current(l))) {
            (GoalPhase::Proposed, _) => Lead::New,
            (_, None) => Lead::Nobody,
            (_, Some(l)) if marks.no_lead == Some(NoLead::Gone) => {
                Lead::Gone(l.into(), s.agent_gone(l, now).flatten())
            }
            (_, Some(l)) => Lead::Is(l.into()),
        };
        let mut ask = |what: &str, by: Option<&str>, since, wants| {
            asks.push(GoalAsk {
                id: format!("{id} {what}"),
                goal: id.clone(),
                text: g.words.text.clone(),
                known: g.words.known.clone(),
                wants,
                by: by.map(str::to_string),
                since,
            });
        };
        if let GoalPhase::Closing(c) = g.phase() {
            ask("close", Some(&c.by), c.at, Wants::Close(c.reached.clone()));
        }
        if let Asked::Waiting(p) = g.asked() {
            let wants = Wants::Change(p.text.clone(), p.why.clone());
            ask("change", Some(&p.by), State::ulid_ts(&p.id), wants);
        }
        for (wait, w) in g.waits.iter().filter(|(_, w)| w.on == OPERATOR) {
            let wants = Wants::Wait(w.what.clone(), w.pr.clone());
            ask(wait, lead.agent(), w.since, wants);
        }
        if *g.phase() == GoalPhase::Proposed {
            ask("start", Some(&g.words.by), g.words.at, Wants::Start);
        }
        let c = s.goal_counts(id);
        let is_blocked = |(task, t): &(&String, &crate::state::Task)| {
            s.goal_of(t) == Some(id.as_str()) && s.task_row(task, t) == Some(TaskRow::Blocked)
        };
        let row = GoalRow {
            id: id.clone(),
            project: g.project.clone(),
            text: g.words.text.clone(),
            known: g.words.known.clone(),
            lead,
            done: c.done,
            all: c.done + c.blocked + c.in_work + c.not_started,
            in_work: c.in_work,
            not_started: c.not_started,
            blocked: match c.blocked {
                0 => Vec::new(),
                _ => (s.tasks.iter().filter(is_blocked))
                    .map(|(_, t)| t.title.clone())
                    .collect(),
            },
            moved: g.moved,
            does_not_move: marks.does_not_move,
            waits,
            said: g.said.clone(),
        };
        rows.push((State::goal_rank(waits, g, marks), row));
    }
    // The board's order: what moved last is first among equals, project by project.
    rows.sort_by(|(a, x), (b, y)| (a, y.moved, &x.id).cmp(&(b, x.moved, &y.id)));
    let mut projects: Vec<String> = Vec::new();
    for (_, row) in &rows {
        if !projects.contains(&row.project) {
            projects.push(row.project.clone());
        }
    }
    rows.sort_by_key(|(_, r)| projects.iter().position(|p| *p == r.project));
    // Those that count come before the ones that only ask for a yes.
    asks.sort_by_key(|a| (matches!(a.wants, Wants::Start), a.since));
    // An answer that was pressed waits for its Undo and no more for the person: the board takes
    // it off the same number.
    let pressed = s.inbox();
    let pressed = pressed.iter().filter(|i| i.answer.is_none() && !is_open(i));
    let projects = s.projects_shown(rows.iter().map(|(_, r)| r.project.as_str()));
    let projects = projects.into_iter().map(str::to_string).collect();
    Goals {
        projects,
        rows: rows.into_iter().map(|(_, r)| r).collect(),
        asks,
        proposals: suggestions(s),
        leads: s.leads_up(now),
        waits: s.waits_for_operator().saturating_sub(pressed.count()),
    }
}

impl Goals {
    pub(super) fn standing_still(&self) -> usize {
        self.rows.iter().filter(|r| r.does_not_move).count()
    }
}

impl GoalRow {
    fn moved_style(&self) -> Style {
        match self.does_not_move {
            true => waits(),
            false => Style::new(),
        }
    }

    fn done_word(&self) -> String {
        match self.all {
            0 => "no task".into(),
            all => format!("{} of {all}", self.done),
        }
    }
}

/// A sentence with no full stop, to go on with.
fn open_end(text: &str) -> &str {
    text.trim_end_matches(['.', ' '])
}

impl GoalAsk {
    /// "Product pages open in under a second: reached?", the end whole where the goal is cut.
    fn line(&self, room: usize) -> String {
        let end = match &self.wants {
            Wants::Close(_) => ": reached?",
            Wants::Change(..) => ": new words?",
            Wants::Wait(..) => ": waits for you",
            Wants::Start => ": start it?",
        };
        let text = flat(&self.text);
        let room = room.saturating_sub(cells_of(end));
        cut(open_end(&text), room) + end
    }

    pub(super) fn cells(&self, now: DateTime<Utc>, room: usize) -> Row<'static> {
        Row::new(vec![
            Cell::from(self.line(room)),
            Cell::from(cut(self.by.as_deref().map_or("", short), 16)),
            Cell::from(age(now, self.since)),
            Cell::from(""),
        ])
    }

    /// The whole of it, in the board's words. `named`: the goal stands on the screen already.
    pub(super) fn reading(&self, width: usize, named: bool) -> Vec<Line<'static>> {
        let by = self.by.as_deref().map_or("Its lead", short);
        let mut l = Vec::new();
        if !named {
            l.push(Line::styled(flat(&self.text), Style::new().bold()));
        }
        l.extend(known_line(&self.known));
        match &self.wants {
            Wants::Close(why) => {
                l.push(Line::raw(format!("Is it reached? {by} says yes.")));
                l.extend(why.iter().map(|w| Line::raw(flat(&format!("- {w}")))));
            }
            Wants::Change(text, why) => {
                l.push(Line::raw(flat(&format!(
                    "Change it? {by} asks for new words: “{text}”"
                ))));
                l.push(Line::raw(flat(&format!("Why: {why}"))));
            }
            Wants::Wait(what, pr) => {
                let pr = pr.as_ref().map_or(String::new(), |pr| format!(" ({pr})"));
                l.push(Line::raw(flat(&format!("Waits for you: {what}{pr}"))));
            }
            Wants::Start => l.push(Line::raw(format!(
                "A new goal, written by {by}. Nobody works for it until you say yes."
            ))),
        }
        l.push(Line::raw(""));
        l.push(Line::from(vec![
            Span::raw("Answer it on the board: "),
            Span::styled("o", Style::new().bold()),
        ]));
        (l.iter()).flat_map(|line| wrap(line, width, 0)).collect()
    }
}

fn known_line(known: &Option<String>) -> Option<Line<'static>> {
    let known = known.as_ref().filter(|k| !k.trim().is_empty())?;
    Some(Line::raw(flat(&format!("Reached when: {known}"))))
}

/// The columns beside the goal's text, as wide as what is in them.
fn columns(rows: &[GoalRow], now: DateTime<Utc>) -> [u16; 3] {
    let most = |cell: &dyn Fn(&GoalRow) -> String, least: usize, most: usize| {
        let cells = rows.iter().map(|r| cells_of(&cell(r)));
        cells.max().unwrap_or(0).clamp(least, most) as u16
    };
    [
        most(&|r| r.lead.word(now), 6, 16),
        most(&GoalRow::done_word, 7, 12),
        5,
    ]
}

/// The list by project, and the chosen goal below.
pub(super) fn goals(app: &App, now: DateTime<Utc>, width: u16) -> View<'_> {
    let all = &app.goals.rows;
    let columns = columns(all, now);
    let room = left_of(width, &columns);
    let rows = (all.iter())
        .map(|g| {
            let lead = g.lead.word(now);
            let lead = Cell::from(cut(&lead, columns[0] as usize)).style(g.lead.style());
            let moved = Cell::from(age(now, g.moved)).style(g.moved_style());
            Row::new(vec![
                Cell::from(cut(&g.text, room)),
                lead,
                Cell::from(g.done_word()),
                moved,
            ])
        })
        .collect();
    let about = (all.get(app.at())).map_or(vec![], |g| about_goal(g, now));
    (
        vec!["GOAL", "LEAD", "DONE", "MOVED"],
        [Constraint::Length(room as u16)]
            .into_iter()
            .chain(columns.map(Constraint::Length))
            .collect(),
        rows,
        about,
    )
}

fn about_goal(g: &GoalRow, now: DateTime<Utc>) -> Vec<Line<'static>> {
    let mut l = vec![Line::styled(flat(&g.text), Style::new().bold())];
    l.extend(known_line(&g.known));
    let mut said: Vec<Span> = Vec::new();
    if g.waits > 0 {
        let word = if g.waits == 1 { "waits" } else { "wait" };
        said.push(Span::styled(format!("{} {word} for you", g.waits), waits()));
    }
    if g.in_work > 0 {
        said.push(Span::raw(format!("{} in work", g.in_work)));
    }
    match &g.blocked[..] {
        [] => {}
        [one] => said.push(Span::raw(format!("1 blocked: {one}"))),
        more => said.push(Span::raw(format!("{} blocked", more.len()))),
    }
    if g.not_started > 0 {
        said.push(Span::raw(format!("{} not started", g.not_started)));
    }
    let mut line = Line::default();
    for span in said {
        if !line.spans.is_empty() {
            line.push_span(" · ");
        }
        line.push_span(span);
    }
    if !line.spans.is_empty() {
        l.push(line);
    }
    match &g.lead {
        Lead::New => l.push(Line::raw("Nobody works for it until you say yes.")),
        Lead::Nobody => l.push(Line::styled("Nobody leads it.", waits())),
        Lead::Gone(id, _) => {
            let gone = format!("Its lead {} is {}.", short(id), g.lead.word(now));
            l.push(Line::styled(gone, waits()));
        }
        Lead::Is(_) => {}
    }
    if g.does_not_move {
        l.push(Line::styled(
            format!("It has not moved for {}.", age(now, g.moved)),
            waits(),
        ));
    }
    if let Some(s) = &g.said {
        let who = short(&s.by);
        l.push(Line::raw(flat(&format!(
            "{who}, {} ago: “{}”",
            age(now, s.at),
            s.text
        ))));
    }
    l
}

/// Under an empty Inbox: how the goals stand, a line each.
pub(super) fn goals_below(app: &App, now: DateTime<Utc>, width: usize) -> Vec<Line<'static>> {
    let all = &app.goals.rows;
    if all.is_empty() {
        return Vec::new();
    }
    let [lead, done, moved] = columns(all, now).map(usize::from);
    let room = width.saturating_sub(lead + done + moved + 6);
    let mut l = vec![Line::styled("  Goals", Style::new().bold())];
    l.extend(all.iter().map(|g| {
        let text = cut(&g.text, room);
        let who = cut(&g.lead.word(now), lead);
        Line::from(vec![
            Span::raw(format!("  {} ", pad(&text, room))),
            Span::styled(pad(&who, lead), g.lead.style()),
            Span::raw(format!(" {:<done$} ", g.done_word())),
            Span::styled(age(now, g.moved), g.moved_style()),
        ])
    }));
    l
}

/// The goal of a command line that waits for its lead's name (`goal give <goal> …`).
pub(super) fn to_lead<'a>(app: &'a App, buf: &str) -> Option<&'a GoalRow> {
    let words: Vec<&str> = buf.split(' ').collect();
    let ["goal", "give", goal, _] = words[..] else {
        return None;
    };
    app.goals.rows.iter().find(|g| g.id == goal)
}

/// Who can take it: the leads that are up, as the board lists them, without the one it has. A
/// short name two of them share stays whole.
pub(super) fn who_can_lead(app: &App, g: &GoalRow) -> Vec<String> {
    let others = app.goals.leads.iter();
    let others: Vec<&String> = others.filter(|l| g.lead.agent() != Some(l)).collect();
    let is_one = |name: &str| app.state.agents_named(name).len() < 2;
    let name = |l: &&String| match is_one(short(l)) {
        true => short(l).to_string(),
        false => l.to_string(),
    };
    others.iter().map(name).collect()
}

/// Over the keys while the lead's name is typed: who there is, and the board's other way.
pub(super) fn leads_line(app: &App, g: &GoalRow, width: usize) -> Vec<Line<'static>> {
    let names = who_can_lead(app, g);
    let mut line = match names[..] {
        [] => "No other lead is up.".to_string(),
        _ => cut(&format!("Type who leads it: {}", names.join("  ")), width),
    };
    // The board gives a goal somebody said yes to; `o` is this row's own page.
    let there = g.lead != Lead::New && app.tab == Tab::Goals && app.chosen() == Some(g.id.clone());
    if !there {
        return vec![Line::raw(line)];
    }
    let end = "or Esc, then o: the coordinator chooses";
    if cells_of(&line) + 3 + cells_of(end) <= width {
        line = format!("{line}   {end}");
        return vec![Line::raw(line)];
    }
    vec![Line::raw(line), Line::raw(end)]
}

/// The names between the rows of a list, each before the row it stands over.
pub(super) fn groups(app: &App) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let names: Vec<String> = match app.tab {
        Tab::Goals => app.goals.rows.iter().map(|g| g.project.clone()).collect(),
        Tab::Inbox => (entries(app).iter())
            .map(|e| e.group().to_string())
            .collect(),
        _ => return out,
    };
    for (at, name) in names.into_iter().enumerate() {
        if out.last().is_none_or(|(_, last)| *last != name) {
            out.push((at, name));
        }
    }
    out
}
