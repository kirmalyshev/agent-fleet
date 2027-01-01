//! The Inbox: what waits for the person, in the board's order and words.

use super::*;
use crate::state::{Ask, IN_THE_INBOX, InboxItem, SENT_BACK, SENT_BACK_FOR};

pub(super) const BLOCKS: &str = "Blocks work";
pub(super) const NOT_URGENT: &str = "Not urgent";
pub(super) const ANSWERED: &str = "Answered";
pub(super) const APPROVED: &str = "Approved";
pub(super) const WHY_YOU: &str = "Why you: ";
pub(super) const PROPOSED: &str = "Proposed by agents";

/// One proposal of work that nobody has decided on.
pub(super) struct Suggestion {
    /// Of the row.
    id: String,
    name: String,
    pub(super) by: String,
    project: String,
    pub(super) text: String,
    gain: Option<String>,
    cost: Option<String>,
    at: DateTime<Utc>,
    /// How many more of its project wait, that the Inbox does not show.
    more: usize,
}

pub(super) fn suggestions(s: &State) -> Vec<Suggestion> {
    let waiting = s.waiting_proposals();
    let (shown, rest) = waiting.split_at(waiting.len().min(IN_THE_INBOX));
    let more = |project: &str| rest.iter().filter(|(_, p)| p.project == project).count();
    (shown.iter())
        .map(|(name, p)| Suggestion {
            id: format!("proposal {name}"),
            name: (*name).clone(),
            by: p.by.clone(),
            project: p.project.clone(),
            text: p.text.clone(),
            gain: p.gain.clone(),
            cost: p.cost.clone(),
            at: p.at,
            more: more(&p.project),
        })
        .collect()
}

impl Suggestion {
    fn cells(&self, now: DateTime<Utc>, room: usize) -> Row<'static> {
        Row::new(vec![
            Cell::from(cut(&flat(&self.text), room)),
            Cell::from(cut(short(&self.by), 16)),
            Cell::from(age(now, self.at)),
            Cell::from(""),
        ])
    }

    /// The whole of it, in the board's words.
    pub(super) fn reading(&self, now: DateTime<Utc>, width: usize) -> Vec<Line<'static>> {
        let by = format!(
            "{}, for {}, {} ago",
            short(&self.by),
            self.project,
            age(now, self.at)
        );
        let mut l = vec![
            Line::styled(flat(&self.text), Style::new().bold()),
            Line::styled(flat(&by), dim()),
        ];
        for (name, said) in [("Gain", &self.gain), ("Cost", &self.cost)] {
            l.extend(said.iter().map(|said| {
                Line::from(vec![
                    Span::styled(format!("{name} "), Style::new().bold()),
                    Span::raw(flat(said)),
                ])
            }));
        }
        if self.more > 0 {
            l.push(Line::raw(""));
            let more = format!("{} more in {}", self.more, self.project);
            l.push(Line::raw(flat(&more)));
        }
        (l.iter()).flat_map(|line| wrap(line, width, 0)).collect()
    }

    /// It whole over the screen.
    pub(super) fn whole(&self, now: DateTime<Utc>) -> Output {
        let lines = self.reading(now, usize::MAX);
        let line = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect();
        let lines: Vec<String> = lines.iter().map(line).collect();
        Output {
            title: format!("{PROPOSED}: {}", self.name),
            text: lines.join("\n"),
            then: None,
        }
    }
}

/// A command line of an ask (#1641) stands out under the machine it is for, and shows what a
/// reader would not see; any other line is as the asker wrote it.
fn context_line(line: &str) -> Line<'static> {
    let Some((machine, command)) = crate::state::parse_command_line(line) else {
        return Line::raw(line.to_string());
    };
    let shown: String = command
        .chars()
        .map(|c| match crate::state::is_hidden_char(c) {
            true => format!("⟨U+{:04X}⟩", u32::from(c)),
            false => c.to_string(),
        })
        .collect();
    let on = machine.map_or("run:".into(), |m| format!("run on {m}:"));
    Line::from(vec![
        Span::styled(format!("{on}  "), dim()),
        Span::styled(shown, Style::new().bold()),
    ])
}

/// Nobody has answered it, here or on the board.
pub(super) fn is_open(i: &InboxItem) -> bool {
    i.answer.is_none() && i.pending.is_none()
}

/// One row of the Inbox.
pub(super) enum Entry<'a> {
    Question(Box<InboxItem>),
    Goal(&'a GoalAsk),
    /// It waits for nobody, and is not counted.
    Proposal(&'a Suggestion),
}

impl Entry<'_> {
    pub(super) fn id(&self) -> &str {
        match self {
            Entry::Question(i) => &i.id,
            Entry::Goal(g) => &g.id,
            Entry::Proposal(p) => &p.id,
        }
    }

    /// The name it stands under.
    pub(super) fn group(&self) -> &'static str {
        match self {
            Entry::Question(i) if is_open(i) => "Questions",
            Entry::Question(_) => ANSWERED,
            Entry::Goal(_) => "Goals",
            Entry::Proposal(_) => PROPOSED,
        }
    }
}

/// The questions that wait, what the goals ask, and what is answered: that last, so that it
/// never moves a goal off the screen. All of one goal alone where one came for them.
pub(super) fn entries(app: &App) -> Vec<Entry<'_>> {
    entries_of(app, app.of.as_deref())
}

/// The same for the goal `of`, or for none in particular.
pub(super) fn entries_of<'a>(app: &'a App, of: Option<&str>) -> Vec<Entry<'a>> {
    let items = app.state.inbox_ordered().into_iter();
    let (open, answered): (Vec<_>, Vec<_>) = items.partition(is_open);
    let question = |i| Entry::Question(Box::new(i));
    let all = (open.into_iter().map(question))
        .chain(app.goals.asks.iter().map(Entry::Goal))
        .chain(answered.into_iter().map(question))
        .chain(app.goals.proposals.iter().map(Entry::Proposal));
    let Some(of) = of else {
        return all.collect();
    };
    all.filter(|e| match e {
        Entry::Question(i) => {
            goal_of_task(&app.state, i.ask.task.as_deref()).as_deref() == Some(of)
        }
        Entry::Goal(g) => g.goal == of,
        Entry::Proposal(_) => false,
    })
    .collect()
}

/// The board's word for where a question stands; an open one that blocks nothing has none.
fn word(i: &InboxItem) -> &'static str {
    // An answer pressed and not sent yet stands for the one it replaces.
    let given = (i.pending.as_ref().map(|p| p.approve)).or(i.answer.as_ref().map(|a| a.approve));
    match i {
        _ if given == Some(true) => APPROVED,
        _ if given.is_some() => ANSWERED,
        i if i.blocks => BLOCKS,
        i if i.ask.not_urgent => NOT_URGENT,
        _ => "",
    }
}

/// `label — detail`: the answer is the option's full text either way.
pub(super) fn parts(option: &str) -> (&str, &str) {
    option.split_once(" — ").unwrap_or((option, ""))
}

/// The option the asker recommends, by its text, its label or its number.
fn recommended(ask: &Ask) -> Option<usize> {
    let r = ask.recommendation.as_deref()?;
    let named = |o: &String| o == r || parts(o).0 == r;
    ask.options.iter().position(named).or_else(|| {
        let n = r.trim().parse::<usize>().ok()?;
        (1..=ask.options.len()).contains(&n).then(|| n - 1)
    })
}

/// Whether `option` asks the person to write something, so it is never sent bare: the asker says
/// so, or its words do (`wants_note`), as on the board. The marked yes of a merge card never does:
/// the hub refuses such a card by the same rule.
pub(super) fn needs_words(ask: &Ask, option: &str) -> bool {
    ask.note_options.iter().any(|o| o == option) || crate::state::wants_note(option)
}

/// Who gets the answer, as the hub sends it: the asker, or who stands in for one that is gone;
/// an implementer's lead is told too.
pub(super) fn receiver(s: &State, i: &InboxItem) -> String {
    if i.ask.by.starts_with("host:") {
        return "the coordinator".into();
    }
    if let Some(to) = i.gone.as_ref().and_then(|g| g.to.as_deref()) {
        return short(to).to_string();
    }
    let to = s.running_now(&i.ask.by);
    let lead = (s.roles.get(&i.ask.by))
        .filter(|r| r.level == crate::event::Level::Implementer)
        .and_then(|r| r.lead.as_deref());
    match lead {
        Some(lead) => format!("{} and {}", short(&to), short(lead)),
        None => short(&to).to_string(),
    }
}

/// A card sent back, in a line.
pub(super) fn sent_back(i: &InboxItem) -> String {
    let decider = i.send_back.as_deref().map(short).unwrap_or("the lead");
    format!("Sent back: {decider} decides")
}

/// "Why you", only when the asker gave a reason.
fn why_you(ask: &Ask) -> Option<String> {
    let said = |s: &Option<String>| s.as_deref().map(str::trim).map(str::to_string);
    let said: Vec<String> = [said(&ask.rule), said(&ask.why)]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    let first = said.first()?;
    let rest = said.get(1).map(|why| {
        let end = |c: char| c == '.' || c.is_whitespace();
        format!("{}. {why}", first.trim_end_matches(end))
    });
    Some(format!(
        "{WHY_YOU}{}",
        rest.unwrap_or_else(|| first.clone())
    ))
}

/// "For: …", when the question's task is under a goal.
fn for_goal(s: &State, ask: &Ask) -> Option<String> {
    let goal = s.goal_of(s.tasks.get(ask.task.as_deref()?)?)?;
    Some(format!("For: {}", s.goals.get(goal)?.words.text))
}

/// One empty line, never two.
fn gap(l: &mut Vec<Line<'static>>) {
    if l.last().is_some_and(|l| l.width() > 0) {
        l.push(Line::raw(""));
    }
}

/// A question for reading, in lines of at most `width`. `whole`: on its own screen, with who
/// asks and the keys that answer; else as the lower part of the list has it. `named`: its goal
/// stands on the screen already.
pub(super) fn reading(
    s: &State,
    i: &InboxItem,
    now: DateTime<Utc>,
    width: usize,
    whole: bool,
    named: bool,
    back: Option<&str>,
) -> Vec<Line<'static>> {
    let mut l: Vec<Line> = Vec::new();
    let add = |l: &mut Vec<Line>, line: Line, indent| l.extend(wrap(&line, width, indent));
    if whole {
        add(
            &mut l,
            Line::styled(flat(&i.ask.question), Style::new().bold()),
            0,
        );
        let mut who = vec![Span::raw(format!(
            "{} asks you, {} ago",
            short(&i.ask.by),
            age(now, i.ask.since)
        ))];
        let word = word(i);
        if !word.is_empty() {
            let style = if i.blocks && is_open(i) {
                waits()
            } else {
                dim()
            };
            who.extend([Span::raw(" · "), Span::styled(word.to_lowercase(), style)]);
        }
        add(&mut l, Line::from(who), 0);
        if i.gone.is_some() {
            add(&mut l, Line::raw("The agent that asked is gone."), 0);
        }
    }
    if let Some(goal) = for_goal(s, &i.ask).filter(|_| !named) {
        add(&mut l, Line::raw(flat(&goal)), 0);
    }
    if whole {
        gap(&mut l);
    }
    // The context keeps the asker's lines and paragraphs.
    for line in i.ask.context.iter().flat_map(|c| c.lines()) {
        let indent = if line.starts_with("- ") { 2 } else { 0 };
        add(&mut l, context_line(line), indent);
    }
    if i.ask.context.is_some() && !i.ask.options.is_empty() {
        gap(&mut l);
    }
    let best = recommended(&i.ask);
    for (n, o) in i.ask.options.iter().enumerate() {
        let o = &flat(o);
        let (label, detail) = parts(o);
        let bold = if best == Some(n) {
            Style::new().bold()
        } else {
            Style::new()
        };
        let mut line = vec![Span::styled(format!("  {}  {label}", n + 1), bold)];
        if !detail.is_empty() {
            line.push(Span::raw(format!(" · {detail}")));
        }
        if best == Some(n) {
            line.push(Span::styled("   recommended", dim()));
        }
        add(&mut l, Line::from(line), 5);
    }
    if let Some(r) = &i.ask.recommendation
        && best.is_none()
    {
        add(&mut l, Line::raw(flat(&format!("Recommended: {r}"))), 0);
    }
    if whole && is_open(i) {
        gap(&mut l);
        l.push(Line::raw("  w  Answer in your own words"));
        if let Some(back) = back {
            let line = format!("  b  Send it back: {} decides", short(back));
            add(&mut l, Line::raw(line), 5);
        }
    }
    if whole && let Some(why) = why_you(&i.ask) {
        gap(&mut l);
        add(&mut l, Line::raw(flat(&why)), 0);
    }
    let given = match (&i.pending, &i.answer) {
        (Some(p), _) => Some((p.at, &p.answer, p.avoidable)),
        (None, Some(a)) => Some((a.at, &a.answer, a.avoidable)),
        (None, None) => None,
    };
    if let Some((at, answer, avoidable)) = given {
        gap(&mut l);
        let back = avoidable == Some(true);
        let said = if back && answer.starts_with(SENT_BACK_FOR) {
            answer.clone()
        } else if back && answer.starts_with(SENT_BACK) {
            sent_back(i)
        } else {
            format!("{} {} ago: {answer}", word(i), age(now, at))
        };
        add(&mut l, Line::raw(flat(&said)), 0);
    }
    l
}

/// The list and, below it, the chosen question.
pub(super) fn inbox(app: &App, now: DateTime<Utc>, width: u16) -> View<'_> {
    let items = entries(app);
    // Answered ones stay on the list for a while: with only those, nothing waits.
    let quiet = |e: &Entry| matches!(e.group(), ANSWERED | PROPOSED);
    let heading = match items.iter().all(quiet) {
        true => nothing(app),
        false => "",
    };
    // Between the columns, and the mark of the chosen row.
    let room = (width as usize).saturating_sub(16 + 5 + BLOCKS.len() + 3 + 2);
    let rows = items
        .iter()
        .map(|e| {
            let i = match e {
                Entry::Question(i) => i,
                Entry::Goal(g) => return g.cells(now, room),
                Entry::Proposal(p) => return p.cells(now, room),
            };
            // The name over the answered ones says it.
            let word = Some(word(i)).filter(|w| *w != ANSWERED).unwrap_or("");
            let style = if word == BLOCKS { waits() } else { dim() };
            Row::new(vec![
                Cell::from(cut(&i.ask.question, room)),
                Cell::from(cut(short(&i.ask.by), 16)),
                Cell::from(age(now, i.ask.since)),
                Cell::from(word).style(style),
            ])
        })
        .collect();
    let below = || match app.of {
        None => goals_below(app, now, width as usize),
        Some(_) => vec![],
    };
    let about = (items.get(app.at())).map_or_else(below, |e| {
        let i = match e {
            Entry::Question(i) => i,
            // Whole, as new words for it are judged by it.
            Entry::Goal(g) => {
                return g.reading(width as usize, is_named_above(app, width as usize));
            }
            Entry::Proposal(p) => return p.reading(now, width as usize),
        };
        let mut l = Vec::new();
        // The row has cut it, so it is whole here.
        let question = flat(&i.ask.question);
        if cut(&question, room) != question {
            let whole = Line::styled(question, Style::new().bold());
            l.extend(wrap(&whole, width as usize, 0));
        }
        l.extend(reading(
            &app.state,
            i,
            now,
            width as usize,
            false,
            app.of.is_some(),
            None,
        ));
        l
    });
    (
        vec![heading, "", "", ""],
        vec![
            Constraint::Min(20),
            Constraint::Length(16),
            Constraint::Length(5),
            Constraint::Length(BLOCKS.len() as u16),
        ],
        rows,
        about,
    )
}
