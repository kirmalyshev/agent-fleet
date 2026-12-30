//! Who decides what in each project, for reading (#2823): the board's Rules screen, in its words.
//! What is changed is changed there.

use serde::Deserialize;

use super::*;

/// The board asks as often; the hub reads the repository once a minute at most.
const AGAIN: Duration = Duration::from_secs(10);

/// `GET /board/goals/rules`, as far as it is shown.
#[derive(Deserialize)]
pub(super) struct Rules {
    mode: Option<Merge>,
    /// The repository's own mode, softer than the person's, so not taken.
    asked: Option<String>,
    waits: Option<Waits>,
    rows: Vec<Decision>,
    #[serde(default)]
    models: Vec<Model>,
    #[serde(default)]
    writes: bool,
    #[serde(rename = "projectLead")]
    lead: Option<ProjectLead>,
}

#[derive(Deserialize)]
struct Merge {
    word: String,
    from: String,
}

/// The pull request a Save opened.
#[derive(Deserialize)]
struct Waits {
    number: u64,
    value: String,
    is: String,
    /// The person merges it, not the fleet.
    #[serde(default)]
    mine: bool,
    /// It holds on the fleet's computer already.
    #[serde(default)]
    holds: bool,
}

#[derive(Deserialize)]
struct Decision {
    decision: String,
    key: Option<String>,
    who: String,
    source: String,
    waits: Option<Waits>,
}

#[derive(Deserialize)]
struct Model {
    role: String,
    model: String,
    /// Set where the repository's own file says it.
    repo: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ProjectLead {
    agent: String,
    #[serde(default)]
    gone: bool,
}

/// Why a project's rules are not shown.
enum Why {
    /// The hub's words about this project.
    Refused(String),
    /// Those that are true of every project: this computer's token is not the shared one.
    NotShared(String),
    /// The hub is older than the screen.
    Old,
    NoAnswer,
}

/// What was read, by project. The last answer stays while it is asked again.
#[derive(Default)]
pub(super) struct RulesRead {
    at: Option<Instant>,
    /// Asked and not answered yet.
    asking: Vec<String>,
    by_project: BTreeMap<String, Result<Rules, Why>>,
}

impl RulesRead {
    pub(super) fn of(&self, project: &str) -> Option<&Rules> {
        self.by_project.get(project)?.as_ref().ok()
    }

    pub(super) fn lead_of(&self, project: &str) -> Option<String> {
        Some(self.of(project)?.lead.as_ref()?.agent.clone())
    }

    /// Asks at the next turn of the loop.
    pub(super) fn again(&mut self) {
        self.at = None;
    }
}

/// The projects to ask for now: a new one at once, none while another tab is shown.
pub(super) fn to_ask(app: &mut App) -> Vec<String> {
    let due = app.rules.at.is_none_or(|at| at.elapsed() >= AGAIN);
    if app.tab != Tab::Rules {
        return Vec::new();
    }
    if due {
        app.rules.at = Some(Instant::now());
    }
    let read = &app.rules;
    let wanted = |p: &&String| {
        !read.asking.contains(p) && (due || !read.by_project.contains_key(p.as_str()))
    };
    let ask: Vec<String> = app.goals.projects.iter().filter(wanted).cloned().collect();
    app.rules.asking.extend(ask.iter().cloned());
    ask
}

/// Takes in what the hub said of `project`.
pub(super) fn took(app: &mut App, project: &str, got: Result<serde_json::Value>) {
    use crate::client::Refused;
    use reqwest::StatusCode;
    let chosen = app.tables[Tab::Rules as usize].selected();
    let chosen = chosen.and_then(|at| app.ids(Tab::Rules).into_iter().nth(at));
    app.rules.asking.retain(|p| p != project);
    let read = match got {
        Ok(got) => match serde_json::from_value::<Rules>(got) {
            Ok(rules) if rules.rows.iter().any(|r| r.key.is_some()) => Ok(rules),
            Ok(_) => Err(Why::Old),
            Err(_) => Err(Why::Refused(UNKNOWN_SHAPE.into())),
        },
        Err(e) => Err(match e.downcast_ref::<Refused>() {
            None => Why::NoAnswer,
            Some(r) if r.status == StatusCode::FORBIDDEN => Why::NotShared(r.message.clone()),
            // No words of the screen's own: the hub has no such address.
            Some(r) if r.status == StatusCode::NOT_FOUND && r.message.is_empty() => Why::Old,
            // As the board has it, from 500 on the hub is away and does not refuse: a proxy speaks
            // for it. The hub's own errors have words.
            Some(r) if r.status.is_server_error() && r.message.is_empty() => Why::NoAnswer,
            Some(r) if r.message.is_empty() => Why::Refused(r.status.to_string()),
            Some(r) => Why::Refused(r.message.clone()),
        }),
    };
    let is_silent = matches!(read, Err(Why::NoAnswer));
    if !(is_silent && app.rules.of(project).is_some()) {
        app.rules.by_project.insert(project.into(), read);
    }
    app.keep([(Tab::Rules, chosen)]);
}

/// Why there is no list at all, where the reason is one for every project.
fn why_none(app: &App) -> Option<String> {
    let read = |p: &String| app.rules.by_project.get(p);
    let all = &app.goals.projects;
    let one_for_all = all.iter().filter_map(read).find_map(|got| match got {
        Err(Why::Old) => {
            Some("This hub is older than the Rules screen. Update it to see them.".to_string())
        }
        Err(Why::NotShared(said)) => Some(format!("{UNREADABLE}: {said}")),
        _ => None,
    });
    let silent = |p| matches!(read(p), Some(Err(Why::NoAnswer)));
    let unknown = !all.is_empty() && all.iter().all(silent);
    one_for_all.or(unknown.then(|| "Not known: the fleet cannot be read.".into()))
}

/// What stands in place of the list, where there is more to say than that no project is there.
pub(super) fn no_rules(app: &App) -> Option<String> {
    why_none(app).filter(|_| app.tab == Tab::Rules)
}

/// The rows of the tab.
pub(super) fn projects_listed(app: &App) -> &[String] {
    match why_none(app) {
        Some(_) => &[],
        None => &app.goals.projects,
    }
}

const UNREADABLE: &str = "Cannot be read";
const UNKNOWN_SHAPE: &str = "the hub's answer has a shape this app does not know";
const NOT_SET: &str = "Not set";
const NOBODY: &str = "Nobody";
/// Said while no Save can be pressed anywhere: the hub reads no repository's file then.
const UNREAD: &str =
    "Who decides: these are the defaults. What a repository says itself is not read yet.";
const WHO_SAYS_YES: &str = "Who says yes to a merge";

/// A merge mode, as a cell has it and as the project's own screen does. A word this build does
/// not know stands as the hub wrote it.
fn merge_words(word: &str) -> (&str, &str) {
    match word {
        "ask" => ("You, each one", "Ask me every time"),
        "visible" => ("You, for what a user sees", "Ask me about what a user sees"),
        "leads" => ("Goal lead", "Leads decide"),
        "never" => ("People, not the fleet", "The fleet does not merge"),
        other => (other, other),
    }
}

/// Heavier where the person decides, as on the board.
fn who_style(who: &str) -> Style {
    match who.starts_with("You") {
        true => waits(),
        false => Style::new(),
    }
}

/// Where a row is set, said only where it is not the default.
fn from(source: &str) -> Option<&'static str> {
    Some(match source {
        "Your settings" => "from your settings",
        "Repository" => "from the repository",
        "Repository, waits for your yes" => "from the repository, waits for your yes",
        _ => return None,
    })
}

impl Waits {
    /// Something is for the person to do before it goes on.
    fn is_theirs(&self) -> bool {
        self.is == "moved" || (self.is == "open" && self.mine && !self.holds)
    }

    /// What became of the Save. `mode`: the merge mode's, not a row's.
    fn said(&self, mode: bool) -> String {
        let n = self.number;
        let then = match (mode, &*self.value) {
            (true, _) => "The new rule holds",
            (_, "you") => "You decide again",
            _ => "The goal lead decides",
        };
        let again = match mode {
            true => "choose it and press Save again, on the board",
            false => "press Change to save again, on the board",
        };
        match (&*self.is, self.holds, self.mine) {
            ("moved", _, true) => {
                format!("Pull request #{n} changed after your yes. Look at it before you merge it.")
            }
            ("moved", holds, _) => {
                let again = if holds {
                    "press Save again, on the board"
                } else {
                    again
                };
                format!(
                    "Pull request #{n} changed after your yes. It waits for your yes again: {again}."
                )
            }
            ("closed", true, _) => format!(
                "Pull request #{n} was closed. The rule still holds here; the repository’s file does not say it."
            ),
            ("closed", ..) => {
                format!("Pull request #{n} was closed. Nothing changed; {again}.")
            }
            ("merged", ..) => format!("Pull request #{n} is merged. It holds in a minute."),
            ("open", true, true) => format!(
                "Saved. It holds now; pull request #{n} puts it in the repository once you merge it."
            ),
            ("open", true, _) => format!(
                "Saved. It holds now; pull request #{n} puts it in the repository. Nothing for you to do."
            ),
            ("open", _, true) => format!(
                "Saved. Merge pull request #{n}, then {}{}.",
                then[..1].to_lowercase(),
                &then[1..]
            ),
            ("open", ..) => {
                format!("Saved. {then} once pull request #{n} merges. Nothing for you to do.")
            }
            // A newer hub's word.
            (is, ..) => format!("Pull request #{n}: {is}"),
        }
    }

    fn line(&self, before: &str, mode: bool) -> Line<'static> {
        let style = if self.is_theirs() {
            waits()
        } else {
            Style::new()
        };
        Line::styled(flat(&format!("{before}{}", self.said(mode))), style)
    }
}

impl Rules {
    fn merge(&self) -> &str {
        self.mode
            .as_ref()
            .map_or(NOT_SET, |m| merge_words(&m.word).0)
    }

    fn who(&self, key: &str) -> &str {
        let row = self.rows.iter().find(|r| r.key.as_deref() == Some(key));
        row.map_or("", |r| &r.who)
    }

    fn led_by(&self) -> String {
        match &self.lead {
            None => NOBODY.into(),
            Some(l) if l.gone => format!("{}, gone", short(&l.agent)),
            Some(l) => short(&l.agent).into(),
        }
    }

    fn lead_style(&self) -> Style {
        match self.lead.as_ref().is_some_and(|l| l.gone) {
            true => waits(),
            false => Style::new(),
        }
    }

    /// Who says yes, where that is set, and a softer mode the repository asks for.
    fn about_merge(&self) -> Vec<Line<'static>> {
        let mut said = format!("{WHO_SAYS_YES}: {NOT_SET}");
        if let Some(m) = &self.mode {
            let label = merge_words(&m.word).1;
            let from = match &*m.from {
                "repository" => "Repository",
                _ => "Your settings",
            };
            said = format!("{WHO_SAYS_YES}: {label}. Set in: {from}");
        }
        let mut l = vec![Line::raw(flat(&said))];
        if let Some(asked) = &self.asked {
            let wanted = merge_words(asked).1;
            let (so, style) = match self.writes {
                true => ("it is off until you say yes", waits()),
                false => ("yours holds", Style::new()),
            };
            l.push(Line::styled(
                flat(&format!(
                    "The repository asks for “{wanted}”. That is softer than your setting, so {so}."
                )),
                style,
            ));
        }
        l.extend(self.waits.as_ref().map(|w| w.line("", true)));
        l
    }

    fn about_lead(&self) -> Line<'static> {
        let said = format!("Project lead: {}", self.led_by());
        Line::styled(said, self.lead_style())
    }

    fn about_models(&self) -> Option<Line<'static>> {
        let named = self.models.iter().map(|m| match m.repo {
            Some(_) => format!("{} {}, from the repository", m.role, m.model),
            None => format!("{} {}", m.role, m.model),
        });
        let named: Vec<String> = named.collect();
        (!named.is_empty()).then(|| Line::raw(flat(&format!("Models: {}", named.join(" · ")))))
    }

    /// All of it, for a frame of `width` cells.
    fn whole(&self, width: usize) -> String {
        let mut l: Vec<String> = Vec::new();
        let mut add = |line: String, indent: usize| {
            let line = Line::raw(format!("{}{line}", " ".repeat(indent)));
            l.extend(wrap(&line, width, indent).iter().map(Line::to_string));
        };
        if !self.writes {
            add(UNREAD.into(), 0);
            add(String::new(), 0);
        }
        for line in self.about_merge() {
            let line = line.to_string();
            match line.split_once(". Set in: ") {
                Some((yes, from)) => {
                    add(yes.into(), 0);
                    add(format!("Set in: {from}"), 2);
                }
                None => add(line, 0),
            }
        }
        add(String::new(), 0);
        let most = |of: &dyn Fn(&Decision) -> usize| self.rows.iter().map(of).max().unwrap_or(0);
        let who = most(&|r| cells_of(&r.who)).max(cells_of("Who decides"));
        let decision = most(&|r| cells_of(&r.decision)).min(width.saturating_sub(who + 1));
        add(format!("{} Who decides", pad("Decision", decision)), 0);
        for r in &self.rows {
            // A long one goes on under itself, never under who decides.
            let lines = wrap(&Line::raw(flat(&r.decision)), decision, 0);
            for (i, line) in lines.iter().enumerate() {
                let who = if i == 0 { &*r.who } else { "" };
                let line = format!("{} {who}", pad(&line.to_string(), decision));
                add(line.trim_end().into(), 0);
            }
            if let Some(from) = from(&r.source) {
                add(from.into(), 2);
            }
            if let Some(w) = &r.waits {
                add(w.said(false), 2);
            }
        }
        add(String::new(), 0);
        add(self.about_lead().to_string(), 0);
        if let Some(models) = self.about_models() {
            add(models.to_string(), 0);
        }
        l.join("\n")
    }
}

/// `Enter`: all rules of the chosen project, over the screen.
pub(super) fn open_rules(app: &mut App) {
    let Some(project) = app.chosen() else {
        return;
    };
    // The frame leaves two cells at each side, and one for its line.
    let width = app.screen.get().map_or(80, |(w, _)| w as usize);
    let text = match app.rules.by_project.get(&project) {
        Some(Ok(rules)) => rules.whole(width.saturating_sub(6)),
        Some(Err(_)) => return app.say("They cannot be read: why stands below the list."),
        None => return app.say("Not read yet."),
    };
    app.mode = Mode::Output(
        Output {
            title: format!("{project}: rules"),
            text,
            then: None,
        },
        0,
    );
}

/// The least room for a project's name.
const NAME: usize = 10;

/// The room for a project's lead.
const LEAD: u16 = 26;

/// One project a row, and the chosen one below.
pub(super) fn rules(app: &App, width: u16) -> View<'_> {
    let wide = width >= WIDE;
    let mut heads = vec![
        "PROJECT",
        "MERGE",
        "WHAT A USER SEES",
        "DEPLOY",
        "TEST SERVER",
    ];
    // The table leaves one cell between two columns; where there is room each keeps one more free.
    let free = usize::from(wide);
    let mut columns: Vec<u16> = [25, 16, 9, 11].map(|c| c + free as u16).to_vec();
    if wide {
        heads.push("PROJECT LEAD");
        columns.push(LEAD);
    }
    // A row says which project it is before anything else: the last columns go first.
    while !columns.is_empty() && left_of(width, &columns) < NAME {
        columns.pop();
        heads.pop();
    }
    let column = left_of(width, &columns);
    let room = column.saturating_sub(free);
    let all = projects_listed(app);
    let rows = (all.iter())
        .map(|p| {
            let mut cells = vec![Cell::from(cut(p, room))];
            match app.rules.by_project.get(p) {
                None => cells.push(Cell::from("Reading…").style(dim())),
                Some(Err(_)) => cells.push(Cell::from(UNREADABLE).style(dim())),
                Some(Ok(r)) => {
                    let who = [
                        r.merge(),
                        r.who("user_sees"),
                        r.who("deploy"),
                        r.who("test_server"),
                    ];
                    let who = who.iter().zip(&columns);
                    cells.extend(who.map(|(w, room)| {
                        Cell::from(cut(w, *room as usize - free)).style(who_style(w))
                    }));
                    if wide {
                        cells.push(
                            Cell::from(cut(&r.led_by(), LEAD as usize)).style(r.lead_style()),
                        );
                    }
                }
            }
            Row::new(cells)
        })
        .collect();
    let about = all.get(app.at()).map_or(vec![], |p| {
        let mut l = Vec::new();
        if cells_of(p) > room {
            l.push(Line::styled(p.clone(), Style::new().bold()));
        }
        match app.rules.by_project.get(p) {
            None => {}
            Some(Ok(r)) => l.extend(about_rules(r, wide)),
            Some(Err(why)) => {
                let why = match why {
                    Why::Refused(said) | Why::NotShared(said) => said,
                    Why::NoAnswer | Why::Old => "the hub did not answer",
                };
                l.push(Line::raw(flat(&format!("{UNREADABLE}: {why}"))));
            }
        }
        l
    });
    let columns = columns.into_iter().map(Constraint::Length);
    let columns = [Constraint::Length(column as u16)]
        .into_iter()
        .chain(columns);
    (heads, columns.collect(), rows, about)
}

/// Below the list: what waits for something first, then what holds in every project.
fn about_rules(r: &Rules, wide: bool) -> Vec<Line<'static>> {
    let mut l = Vec::new();
    if !r.writes {
        l.push(Line::raw(UNREAD));
    }
    l.extend(r.about_merge());
    let saved = r
        .rows
        .iter()
        .filter_map(|row| Some((row, row.waits.as_ref()?)));
    l.extend(saved.map(|(row, w)| w.line(&format!("{}: ", row.decision), false)));
    // At this width it has a column.
    if !wide {
        l.push(r.about_lead());
    }
    l.extend(r.about_models());
    l
}
