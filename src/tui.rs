//! `agent-fleet tui`: the fleet on one screen, live, with the actions an operator takes. Every
//! write goes through the same commands as the CLI, and every action asks first. The command
//! line (`:`) runs the CLI itself, this binary with the screen's own flags, in the background.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event as Key, KeyCode, KeyEventKind,
    KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{Frame, Terminal};

use crate::agent_id::short;
use crate::client::{Held, Press};
use crate::doctor::{Finding, Kill, findings};
use crate::event::{AgentState, Known, TaskState, TaskStateChanged, TaskUnassigned};
use crate::flow::ProjectFlow;
use crate::retire::NotRemoved;
use crate::state::{State, worktree_key, worktree_of};
use crate::sweep::Keep;
use crate::ui::ago;

mod command;
mod goals;
mod going;
mod help;
mod inbox;
mod question;
mod rows;
mod rules;
mod text;
mod top;

use command::*;
use goals::*;
use going::*;
use help::*;
use inbox::*;
use rows::*;
use rules::*;
use text::*;
use top::*;

/// What the screen needs from the CLI: reads with a note on where they came from, and writes.
pub trait Fleet {
    /// The state, and a warning when it is not live (the hub unreachable, a replica instead).
    async fn snapshot(&self) -> Result<(State, Option<String>)>;
    /// Per-project flow; empty where the instance cannot say.
    async fn flow(&self) -> Result<BTreeMap<String, ProjectFlow>> {
        Ok(BTreeMap::new())
    }
    /// What the board's Rules screen is given for one project.
    async fn rules(&self, _project: &str) -> Result<serde_json::Value> {
        anyhow::bail!("the hub did not answer")
    }
    /// An ownership write on `task`, sent with `attempt`: the one the operator decided on, read
    /// from the screen's snapshot, so a newer claim made since refuses it.
    async fn task(&self, task: &str, body: Known, attempt: Option<String>) -> Result<String>;
    async fn tell(&self, agent: &str, text: &str) -> Result<String>;
    /// Answers an Inbox ask, as the board does. `None`: sent, with no Undo.
    async fn answer(&self, ask: &str, press: &Press) -> Result<Option<Held>>;
    /// Takes back a held answer.
    async fn undo(&self, _ask: &str, _held: &str) -> Result<()> {
        anyhow::bail!("the hub did not answer")
    }
    /// Who the board's "Send it back" names on the card of `ask`; `None`: it has no button.
    async fn send_back(&self, _ask: &str) -> Result<Option<String>> {
        Ok(None)
    }
    /// Hands the page to a browser of the person's; what comes back says whether one took it.
    /// `None`: none can be opened from here, as over ssh.
    fn open_page(&self, _address: &str) -> Option<mpsc::Receiver<bool>> {
        None
    }
    /// The CLI as a command line: this binary and the flags the screen runs under.
    fn cli(&self) -> Vec<String>;
    fn instance(&self) -> &str;
    /// The one address the hub is asked at now, of those it has.
    async fn hub(&self) -> String;
    fn host(&self) -> String;
    /// The state of each other instance on this machine that has a fleet, by name.
    async fn other_states(&self) -> Result<Vec<(String, Result<State>)>> {
        Ok(Vec::new())
    }
    /// The extra trees every instance on this machine attributes to its agents
    /// (`sweep::Attribution`).
    fn attribution(&self) -> Result<crate::sweep::Attribution> {
        Ok(Default::default())
    }
    /// The checkout of every repository connected on this machine, by any instance.
    fn checkouts(&self) -> Result<Vec<std::path::PathBuf>> {
        Ok(Vec::new())
    }
    /// The trees a person answered "keep" for, to any instance on this machine.
    fn kept(
        &self,
        _own: &State,
        _others: &crate::worktree::Others,
    ) -> Result<std::collections::BTreeSet<String>> {
        Ok(Default::default())
    }
    /// Positive proof this machine never had a fleet, so an unreadable state hides no agent.
    fn never_had_fleet(&self) -> bool {
        false
    }
}

const REFRESH: Duration = Duration::from_secs(2);
/// The flow folds the log on the hub: read only while the Flow tab is shown.
const FLOW_REFRESH: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Inbox,
    Goals,
    Agents,
    Tasks,
    Rules,
    Worktrees,
    Resources,
    Flow,
    Findings,
    Machines,
    Usage,
}

/// Every list, in the order of `Tab`.
const TABS: [(Tab, &str); 11] = [
    (Tab::Inbox, "Inbox"),
    (Tab::Goals, "Goals"),
    (Tab::Agents, "Agents"),
    (Tab::Tasks, "Tasks"),
    (Tab::Rules, "Rules"),
    (Tab::Worktrees, "Worktrees"),
    (Tab::Resources, "Resources"),
    (Tab::Flow, "Flow"),
    (Tab::Findings, "Findings"),
    (Tab::Machines, "Machines"),
    (Tab::Usage, "Usage"),
];

/// One tab of the line at the top: its number, its name and the lists it holds, one shown at a
/// time.
struct Page {
    number: char,
    name: &'static str,
    lists: &'static [Tab],
}

const PAGES: [Page; 7] = [
    Page {
        number: '1',
        name: "Inbox",
        lists: &[Tab::Inbox],
    },
    Page {
        number: '2',
        name: "Goals",
        lists: &[Tab::Goals],
    },
    Page {
        number: '3',
        name: "Agents",
        lists: &[Tab::Agents],
    },
    Page {
        number: '4',
        name: "Tasks",
        lists: &[Tab::Tasks],
    },
    Page {
        number: '5',
        name: "Rules",
        lists: &[Tab::Rules],
    },
    Page {
        number: '6',
        name: "Work",
        lists: &[Tab::Worktrees, Tab::Resources, Tab::Flow],
    },
    Page {
        number: '7',
        name: "Health",
        lists: &[Tab::Findings, Tab::Machines, Tab::Usage],
    },
];

impl Tab {
    fn name(self) -> &'static str {
        TABS[self as usize].1
    }

    /// The tab of the top line that holds this list: its place in `PAGES`.
    fn page(self) -> usize {
        (PAGES.iter().position(|p| p.lists.contains(&self))).expect("every list is in a tab")
    }

    /// `by` tabs further, on the first list there.
    fn further(self, by: usize) -> Tab {
        PAGES[(self.page() + by) % PAGES.len()].lists[0]
    }

    /// `by` lists further in the same tab.
    fn beside(self, by: usize) -> Tab {
        let lists = PAGES[self.page()].lists;
        let at = lists.iter().position(|t| *t == self).unwrap_or(0);
        lists[(at + by) % lists.len()]
    }
}

/// An action waiting for `y`.
enum Pending {
    Remove(Removal),
    /// The task, the write, its verb and the attempt the screen showed when it was asked.
    Task(String, Box<Known>, &'static str, Option<String>),
    /// A CLI command, run in the background.
    Run(Vec<String>),
}

/// The `x` of one worktree, run between keys: the check before the question, then, after `y`,
/// the check again and the removal.
#[derive(Clone)]
struct Removal {
    /// The instance it runs on: an index into the fleets.
    at: usize,
    repo: String,
    path: String,
    step: Step,
}

#[derive(Clone)]
enum Step {
    Check,
    /// The branch and tip the question was asked about.
    Remove(Option<String>, String),
}

impl Removal {
    fn label(&self) -> String {
        format!("remove {}", home(&self.path))
    }
}

/// What a step of a removal ended in.
enum Stepped {
    /// Nothing stands against it: ask.
    Ask(String, Removal),
    /// The outcome line: removed, or why it stays.
    Done(String),
}

async fn step(fleet: &impl Fleet, mut r: Removal) -> Stepped {
    let kept = |why: String| {
        Stepped::Done(format!(
            "kept {}: {why}; press x again once that is cleared",
            home(&r.path)
        ))
    };
    let (repo, path) = (r.repo.clone(), r.path.clone());
    let (branch, tip) = match &r.step {
        Step::Remove(branch, tip) => (branch.clone(), tip.clone()),
        Step::Check => {
            let read = move || crate::worktree::head(Path::new(&repo), &path);
            match tokio::task::spawn_blocking(read).await {
                Ok(Ok(head)) => head,
                Ok(Err(why)) => return kept(why),
                Err(e) => return kept(format!("the check failed: {e}")),
            }
        }
    };
    // The same check as `dev clean` (`worktree::removable`), on a state read now.
    let here = std::env::current_dir().unwrap_or_default();
    let was = (branch.as_deref(), tip.as_str());
    let checked = crate::worktree::recheck(fleet, Path::new(&r.repo), &r.path, was, &here).await;
    let procs = match checked {
        Ok((_, procs)) => procs,
        Err(why) => return kept(why),
    };
    if matches!(r.step, Step::Check) {
        let machine = crate::fleet_config::machine_dir(fleet.instance());
        let script = crate::retire::caller_script(Path::new(&r.repo), machine.as_deref());
        let how = if !matches!(script, Ok(None)) {
            "the repository's own retire hook"
        } else {
            // lint-allow(proof): the question's wording; `retire` removes, after the check above.
            "git worktree remove"
        };
        let mut ask = format!("remove {} through {how}?", home(&r.path));
        if !procs.is_empty() {
            let pids: Vec<String> = procs.iter().map(|p| p.pid.to_string()).collect();
            ask += &format!(
                " (processes {} run in it and are left running: K kills them after)",
                pids.join(" ")
            );
        }
        r.step = Step::Remove(branch, tip);
        return Stepped::Ask(ask, r);
    }
    // `retire` reads git as it locks: off the screen's thread too.
    let (repo, path) = (r.repo.clone(), r.path.clone());
    let machine = crate::fleet_config::machine_dir(fleet.instance());
    let rt = tokio::runtime::Handle::current();
    let removed =
        tokio::task::spawn_blocking(move || rt.block_on(retire(&repo, &path, machine.as_deref())))
            .await;
    match removed {
        Ok(Ok(note)) => {
            let gh = crate::forge::program();
            let mut line = removed_line(fleet, &gh, &r.repo, &r.path, branch.as_deref()).await;
            if let Some(note) = note {
                line += &format!("; {note}");
            }
            Stepped::Done(line)
        }
        Ok(Err(e)) => Stepped::Done(e.to_string()),
        Err(e) => Stepped::Done(format!("the removal failed: {e}")),
    }
}

/// A step ended. A question is asked only over the instance's own screen with nothing else open.
fn stepped(app: &mut App, got: Stepped) {
    let Some(r) = app.removal.take() else {
        return;
    };
    let label = format!("{}{}", app.label_at(r.at), r.label());
    if let Some(i) = app.jobs.iter().position(|j| *j == label) {
        app.jobs.remove(i);
    }
    match got {
        Stepped::Ask(ask, next) if next.at == app.on && app.is_free() => {
            app.note = None;
            app.mode = Mode::Confirm(ask, Pending::Remove(next));
        }
        Stepped::Ask(..) => app.say(format!("{label}: not asked, press x there again")),
        Stepped::Done(line) => {
            app.say(format!("{}{line}", app.label_at(r.at)));
            app.loaded = None;
        }
    }
}

/// Hands `r` to the main loop, which runs it.
fn begin(app: &mut App, r: Removal) {
    let label = format!("{}{}", app.label_at(r.at), r.label());
    app.say(match r.step {
        Step::Check => format!("checking {label}"),
        Step::Remove(..) => format!("running {label}"),
    });
    app.jobs.push(label);
    app.removal = Some(r);
}

/// Whether an agent that is up works in the tree, on the screen's instance or another.
fn agent_in(app: &App, host: &str, path: &str) -> bool {
    let key = worktree_key(host, path);
    (app.instances.iter()).any(|i| i.busy.iter().any(|(h, p)| h == host && p == path))
        || (app.state.agents.values())
            .any(|a| worktree_of(&app.state, a).is_some_and(|(k, _)| *k == key))
}

/// What a line of text is typed for.
#[derive(Clone)]
enum Input {
    Tell(String),
    Command,
}

/// A command's whole output, and for a spawn's dry run the spawn `y` starts.
#[derive(Clone)]
struct Output {
    title: String,
    text: String,
    then: Option<Vec<String>>,
}

enum Mode {
    Normal,
    Confirm(String, Pending),
    Input(Input, String),
    Output(Output, u16),
    Help,
}

/// A finished background command.
struct Done {
    args: Vec<String>,
    ok: bool,
    out: String,
    then: Option<Vec<String>>,
    /// The instance it ran against, under `tui --all`.
    on: Option<String>,
    /// That instance's index: a dry run's spawn stays behind `y` only while it is on screen.
    at: usize,
}

struct App {
    tab: Tab,
    /// The instance on screen was read once; until then nothing is said of what waits.
    known: bool,
    /// The question on the whole screen.
    open: Option<question::Open>,
    /// Words typed for a question and not sent, by its id.
    drafts: BTreeMap<String, question::Words>,
    /// The screen as last drawn, once it was: columns and rows.
    screen: std::cell::Cell<Option<(u16, u16)>>,
    tables: [TableState; TABS.len()],
    state: State,
    /// Read off `state` at each refresh.
    goals: Goals,
    /// The goal whose questions or tasks alone are listed.
    of: Option<String>,
    /// Where `Esc` leads, the last step last.
    back: Vec<Place>,
    /// The page a browser was asked to open.
    opening: Option<(String, mpsc::Receiver<bool>)>,
    found: Vec<Finding>,
    warn: Option<String>,
    /// What is said, and until when.
    note: Option<(String, Instant)>,
    mode: Mode,
    loaded: Option<Instant>,
    /// The commands still running, as typed.
    jobs: Vec<String>,
    last: Option<Output>,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    /// The instance on screen: an index into the fleets the screen runs with.
    on: usize,
    /// Every instance, in the order of the fleets; more than one only under `tui --all`.
    instances: Vec<Summary>,
    /// The instance on screen's per-project flow (#568), read when the Flow tab is shown, at most every `FLOW_REFRESH`: it folds
    /// the log, so it is not read with the state.
    flow: BTreeMap<String, ProjectFlow>,
    /// Who decides what in each project, asked while the Rules tab is shown.
    rules: RulesRead,
    /// The removal running; one at a time.
    removal: Option<Removal>,
}

/// The home directory as `~`, also inside `<host>:<path>` keys.
fn home(p: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() => p.replace(&format!("{h}/"), "~/"),
        _ => p.to_string(),
    }
}

fn state_name<T: serde::Serialize>(v: T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn agent_style(s: AgentState) -> Style {
    match s {
        AgentState::Working => Style::new().fg(Color::Green),
        AgentState::Blocked => waits(),
        AgentState::Unknown => dim(),
        AgentState::Idle | AgentState::Done => Style::new(),
    }
}

/// Red only where nobody but the person can fix it, as on the board.
fn kind_style(f: &Finding) -> Style {
    match f.kind {
        _ if f.only_you() => alarm(),
        "hung" | "orphan" | "duplicate" | "breach" | "heavy" | "unpushed" | "forgotten"
        | "queued" | "refused" | "quota" => Style::new().fg(Color::Yellow),
        _ => dim(),
    }
}

/// How long ago in one unit: "2h", where `ago` says "2h10m".
fn age(now: DateTime<Utc>, ts: DateTime<Utc>) -> String {
    let s = ago(now, ts);
    match s.split_once('h') {
        Some((hours, _)) => format!("{hours}h"),
        None => s,
    }
}

fn mb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1}G", kb as f64 / (1024.0 * 1024.0))
    } else {
        format!("{}M", kb / 1024)
    }
}

impl App {
    fn new() -> App {
        let (tx, rx) = mpsc::channel();
        App {
            tab: Tab::Inbox,
            known: false,
            open: None,
            drafts: BTreeMap::new(),
            screen: Default::default(),
            tables: Default::default(),
            state: State::default(),
            goals: Goals::default(),
            of: None,
            back: Vec::new(),
            opening: None,
            found: Vec::new(),
            warn: None,
            note: None,
            mode: Mode::Normal,
            loaded: None,
            jobs: Vec::new(),
            last: None,
            tx,
            rx,
            on: 0,
            instances: Vec::new(),
            flow: BTreeMap::new(),
            rules: RulesRead::default(),
            removal: None,
        }
    }

    /// Several instances on one screen (`tui --all`).
    fn multi(&self) -> bool {
        self.instances.len() > 1
    }

    /// `<instance>: ` before a prompt or an outcome under `tui --all`, so it is plain which
    /// instance an action goes to.
    fn label(&self, name: &str) -> String {
        if self.multi() {
            format!("{name}: ")
        } else {
            String::new()
        }
    }

    fn label_at(&self, at: usize) -> String {
        self.instances
            .get(at)
            .map_or_else(String::new, |i| self.label(&i.name))
    }

    /// Puts the next (or previous) instance on screen. Its rows replace the last one's only once
    /// its own state is read, so no row of one instance is ever shown or acted on under another.
    fn switch(&mut self, forward: bool) {
        let n = self.instances.len();
        if n < 2 {
            return;
        }
        self.on = (self.on + if forward { 1 } else { n - 1 }) % n;
        self.state = State::default();
        self.goals = Goals::default();
        self.of = None;
        self.back.clear();
        self.known = false;
        self.found.clear();
        self.flow.clear();
        self.rules = RulesRead::default();
        self.warn = None;
        self.tables = Default::default();
        self.loaded = None;
        // A dry run's spawn belongs to the instance it ran on.
        if let Some(l) = &mut self.last {
            l.then = None;
        }
        let name = self.instances[self.on].name.clone();
        self.say(format!("instance {name}"));
    }

    fn at(&self) -> usize {
        self.tables[self.tab as usize].selected().unwrap_or(0)
    }

    /// The rows of `tab` by what they are about, in the order shown. Every key acts on the one
    /// chosen, and a refresh keeps the choice on it.
    fn ids(&self, tab: Tab) -> Vec<String> {
        let s = &self.state;
        match tab {
            Tab::Inbox => entries(self).iter().map(|e| e.id().to_string()).collect(),
            Tab::Goals => self.goals.rows.iter().map(|g| g.id.clone()).collect(),
            Tab::Agents => (agents_in_order(s).into_iter())
                .map(|(id, _)| id.clone())
                .collect(),
            Tab::Worktrees => self.worktree_keys(),
            Tab::Tasks => (tasks_shown(self).into_iter())
                .map(|(id, _)| id.clone())
                .collect(),
            Tab::Rules => projects_listed(self).to_vec(),
            Tab::Findings => (self.found.iter())
                .map(|f| format!("{} {}", f.kind, f.subject))
                .collect(),
            Tab::Resources => (s.resources.keys())
                .chain(s.limits.keys())
                .chain(s.quotas.keys())
                .cloned()
                .collect(),
            Tab::Machines => s.hosts.keys().cloned().collect(),
            Tab::Flow => (flow_rows(self).into_iter())
                .map(|(p, w)| flow_id(p, w))
                .collect(),
            Tab::Usage => (usage_agents(s).into_iter())
                .map(|(id, _)| id.clone())
                .collect(),
        }
    }

    fn rows(&self) -> usize {
        self.ids(self.tab).len()
    }

    fn chosen(&self) -> Option<String> {
        self.ids(self.tab).into_iter().nth(self.at())
    }

    /// Puts the choice of `tab` on the row about `id`; false: there is none.
    fn choose(&mut self, tab: Tab, id: &str) -> bool {
        let at = self.ids(tab).iter().position(|i| i == id);
        if at.is_some() {
            self.tables[tab as usize].select(at);
        }
        at.is_some()
    }

    /// After a refresh: each table's choice stays on the row it was on.
    fn keep(&mut self, chosen: impl IntoIterator<Item = (Tab, Option<String>)>) {
        for (tab, id) in chosen {
            // Two findings can be of one kind about one thing: a row that still has its id stays.
            let at = self.tables[tab as usize].selected();
            let stays = id.is_some() && at.and_then(|at| self.ids(tab).into_iter().nth(at)) == id;
            if stays || id.is_some_and(|id| self.choose(tab, &id)) {
                continue;
            }
            let n = self.ids(tab).len();
            let t = &mut self.tables[tab as usize];
            t.select(match n {
                0 => None,
                n => Some(t.selected().unwrap_or(0).min(n - 1)),
            });
        }
    }

    /// Nothing is open that a question or an output would cover.
    fn is_free(&self) -> bool {
        matches!(self.mode, Mode::Normal) && self.open.is_none()
    }

    fn fresh_note(&self) -> Option<&str> {
        let (note, until) = self.note.as_ref()?;
        (Instant::now() < *until).then_some(note)
    }

    /// Worktrees, then orphaned directories (gone, but processes still run there).
    fn worktree_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.state.worktrees.keys().cloned().collect();
        keys.extend(
            self.state
                .worktree_procs
                .iter()
                .filter(|(_, p)| p.procs.orphaned)
                .map(|(k, _)| k.clone()),
        );
        keys
    }

    fn findings_for(&self, subject: &str) -> Vec<&Finding> {
        self.found
            .iter()
            .filter(|f| f.subject == subject || f.subject.split(" + ").any(|s| s == subject))
            .collect()
    }

    fn say(&mut self, s: impl Into<String>) {
        self.say_for(s, Duration::from_secs(6));
    }

    fn say_for(&mut self, s: impl Into<String>, time: Duration) {
        self.note = Some((s.into(), Instant::now() + time));
    }

    fn select(&mut self, delta: isize) {
        let n = self.rows();
        let t = &mut self.tables[self.tab as usize];
        if n == 0 {
            t.select(None);
            return;
        }
        let at = t.selected().unwrap_or(0) as isize;
        t.select(Some((at + delta).rem_euclid(n as isize) as usize));
    }
}

/// The screen over `fleets`, one instance each, starting on `fleets[on]`. With one fleet it is
/// the single-instance screen; with several (`tui --all`), `[` and `]` switch between them.
pub async fn run<F: Fleet>(fleets: &[F], on: usize) -> Result<()> {
    let mut term = ratatui::init();
    // Else a line end in pasted words is an `Enter`, and a `y` after it sends them.
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let result = main_loop(&mut term, fleets, on, next_key).await;
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

/// What was typed, waited for a tenth of a second at most.
fn next_key() -> std::io::Result<Option<Key>> {
    Ok(match event::poll(Duration::from_millis(100))? {
        true => Some(event::read()?),
        false => None,
    })
}

async fn main_loop<F: Fleet>(
    term: &mut Terminal<impl ratatui::backend::Backend>,
    fleets: &[F],
    on: usize,
    mut next: impl FnMut() -> std::io::Result<Option<Key>>,
) -> Result<()> {
    let mut app = App {
        on: on.min(fleets.len().saturating_sub(1)),
        instances: (fleets.iter())
            .map(|f| Summary {
                name: f.instance().to_string(),
                text: "reading".into(),
                style: Style::new(),
                busy: Vec::new(),
            })
            .collect(),
        ..App::new()
    };
    // Each instance's read in flight. They are polled between keys, never awaited, so a hub that
    // is slow to answer holds up neither the keys nor the other instances.
    let mut reading: Vec<_> = fleets.iter().map(|_| None).collect();
    let mut flowing = None;
    let mut removing = None;
    let mut answering = None;
    let mut offering = None;
    let mut asking = Vec::new();
    let mut flow_at: Option<(usize, Instant)> = None;
    loop {
        // The futures below are only polled. tokio gives this task a budget of reads and refills
        // it when the task yields; with none left each of them stays pending for good.
        tokio::task::yield_now().await;
        if flowing.is_none()
            && app.tab == Tab::Flow
            && flow_at.is_none_or(|(i, t)| i != app.on || t.elapsed() >= FLOW_REFRESH)
        {
            flow_at = Some((app.on, Instant::now()));
            flowing = Some((app.on, Box::pin(fleets[app.on].flow())));
        }
        if let Some((i, f)) = flowing.as_mut()
            && let Some(got) = f.now_or_never()
        {
            // A read for the instance left since is dropped: its rows never show under another.
            if *i == app.on
                && let Ok(got) = got
            {
                app.flow = got;
            }
            flowing = None;
        }
        for project in to_ask(&mut app) {
            let (on, name) = (app.on, project.clone());
            let fleet = &fleets[on];
            let read = async move { fleet.rules(&name).await };
            asking.push((on, project, Box::pin(read)));
        }
        asking.retain_mut(|(on, project, read)| {
            let Some(got) = read.now_or_never() else {
                return true;
            };
            if *on == app.on {
                took(&mut app, project, got);
            }
            false
        });
        while let Ok(done) = app.rx.try_recv() {
            finished(&mut app, done);
        }
        opened(&mut app);
        if removing.is_none()
            && let Some(r) = app.removal.clone()
        {
            // Unconstrained: one round takes it as far as it can go.
            let run = step(&fleets[r.at], r);
            removing = Some(Box::pin(tokio::task::unconstrained(run)));
        }
        if let Some(got) = removing.as_mut().and_then(|f| f.now_or_never()) {
            removing = None;
            stepped(&mut app, got);
        }
        if answering.is_none()
            && let Some(job) = question::job(&app)
        {
            answering = Some(Box::pin(question::run(&fleets[app.on], job)));
        }
        if let Some(got) = answering.as_mut().and_then(|f| f.now_or_never()) {
            answering = None;
            question::done(&mut app, got);
        }
        if offering.is_none()
            && let Some(job) = question::to_offer(&mut app)
        {
            offering = Some(Box::pin(question::run(&fleets[app.on], job)));
        }
        if let Some(got) = offering.as_mut().and_then(|f| f.now_or_never()) {
            offering = None;
            question::done(&mut app, got);
        }
        if app.loaded.is_none_or(|t| t.elapsed() >= REFRESH) {
            app.loaded = Some(Instant::now());
            for (r, f) in reading.iter_mut().zip(fleets) {
                if r.is_none() {
                    *r = Some(Box::pin(f.snapshot()));
                }
            }
        }
        for (i, r) in reading.iter_mut().enumerate() {
            if let Some(got) = r.as_mut().and_then(|r| r.now_or_never()) {
                *r = None;
                loaded(&mut app, i, got, Utc::now());
            }
        }
        let now = Utc::now();
        term.draw(|f| draw(f, &app, fleets, now))?;
        let k = match next()? {
            Some(Key::Key(k)) => k,
            Some(Key::Paste(text)) => {
                question::paste(&mut app, &text);
                continue;
            }
            _ => continue,
        };
        if k.kind != KeyEventKind::Press {
            continue;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return Ok(());
        }
        if !press(&mut app, fleets, k.code).await {
            return Ok(());
        }
    }
}

/// Reads every instance's state at once and takes each in, as the screen does between keys.
#[cfg(test)]
async fn refresh<F: Fleet>(app: &mut App, fleets: &[F]) {
    if app.instances.len() != fleets.len() {
        app.instances = (fleets.iter())
            .map(|f| {
                summary(
                    f.instance().to_string(),
                    &Err(anyhow::anyhow!("")),
                    Utc::now(),
                )
            })
            .collect();
    }
    let got = futures_util::future::join_all(fleets.iter().map(|f| f.snapshot())).await;
    for (i, got) in got.into_iter().enumerate() {
        loaded(app, i, got, Utc::now());
    }
    app.loaded = Some(Instant::now());
}

/// One instance's state, from its hub or replica, or why there is none: its line in the strip,
/// and the tabs when it is the one on screen. One that is down leaves the others as they are.
fn loaded(app: &mut App, i: usize, got: Result<(State, Option<String>)>, now: DateTime<Utc>) {
    let name = app.instances[i].name.clone();
    app.instances[i] = summary(name, &got, now);
    if i != app.on {
        return;
    }
    let chosen = TABS.map(|(tab, _)| {
        let at = app.tables[tab as usize].selected();
        (tab, at.and_then(|at| app.ids(tab).into_iter().nth(at)))
    });
    match got {
        Ok((s, warn)) => {
            app.found = findings(&s, now);
            // What only the person can fix comes first.
            app.found.sort_by_key(|f| !f.only_you());
            app.goals = goals_of(&s, now);
            app.state = s;
            app.warn = warn;
            app.known = true;
        }
        Err(e) => app.warn = Some(format!("{e:#}")),
    }
    app.keep(chosen);
    question::refreshed(app);
}

/// Handles a key in any mode; every action goes to the instance on screen. `false` quits.
async fn press<F: Fleet>(app: &mut App, fleets: &[F], code: KeyCode) -> bool {
    let fleet = &fleets[app.on];
    match std::mem::replace(&mut app.mode, Mode::Normal) {
        Mode::Help => {}
        Mode::Confirm(_, Pending::Run(args)) if code == KeyCode::Char('y') => {
            start(app, fleet, args, None)
        }
        Mode::Confirm(_, Pending::Remove(r)) if code == KeyCode::Char('y') => {
            // An agent may have come up there while the question was open.
            if agent_in(app, &fleet.host(), &r.path) {
                app.say("an agent works there now: nothing removed");
            } else {
                begin(app, r);
            }
        }
        Mode::Confirm(_, pending) if code == KeyCode::Char('y') => {
            let msg = act(fleet, pending).await;
            app.say(format!("{}{msg}", app.label(fleet.instance())));
            app.loaded = None;
        }
        Mode::Confirm(..) => app.say("cancelled"),
        Mode::Output(out, scroll) => match code {
            KeyCode::Char('y') if out.then.is_some() => {
                if let Some(l) = &mut app.last {
                    l.then = None;
                }
                start(app, fleet, out.then.unwrap_or_default(), None);
            }
            KeyCode::Down | KeyCode::Char('j') => app.mode = Mode::Output(out, scroll + 1),
            KeyCode::Up | KeyCode::Char('k') => {
                app.mode = Mode::Output(out, scroll.saturating_sub(1))
            }
            KeyCode::PageDown => app.mode = Mode::Output(out, scroll + 10),
            KeyCode::PageUp => app.mode = Mode::Output(out, scroll.saturating_sub(10)),
            _ => {}
        },
        Mode::Input(what, mut buf) => match code {
            KeyCode::Esc => app.say("cancelled"),
            KeyCode::Enter if !buf.trim().is_empty() => entered(app, fleet, what, buf),
            KeyCode::Tab if matches!(what, Input::Command) => {
                complete(app, &mut buf, fleet.instance());
                app.mode = Mode::Input(what, buf);
            }
            KeyCode::Backspace => {
                buf.pop();
                app.mode = Mode::Input(what, buf);
            }
            KeyCode::Char(c) => {
                buf.push(c);
                app.mode = Mode::Input(what, buf);
            }
            _ => app.mode = Mode::Input(what, buf),
        },
        Mode::Normal if is_going(app, code) => {
            if let KeyCode::Char(c) = code {
                going(app, c, fleet).await;
            }
        }
        Mode::Normal if app.open.is_some() => question::key(app, code),
        Mode::Normal if app.multi() && matches!(code, KeyCode::Char('[' | ']')) => {
            app.switch(code == KeyCode::Char(']'))
        }
        // Quitting would drop the locks of a removal under way (ctrl-c still quits).
        Mode::Normal
            if code == KeyCode::Char('q')
                && matches!(
                    &app.removal,
                    Some(Removal {
                        step: Step::Remove(..),
                        ..
                    })
                ) =>
        {
            app.say("a removal is running: q again once it ends")
        }
        Mode::Normal => return key(app, code, fleet).await,
    }
    true
}

/// A typed line: a message to send, a command to run, an answer to give. Each asks first.
fn entered(app: &mut App, fleet: &impl Fleet, what: Input, buf: String) {
    let text = buf.trim().to_string();
    match what {
        Input::Tell(agent) => {
            let args = ["tell", &agent, "NOTE", "tui", &text].map(str::to_string);
            app.mode = Mode::Confirm(
                format!("tell {}: {text}?", short(&agent)),
                Pending::Run(args.to_vec()),
            );
        }
        Input::Command => match words(&text).and_then(plan) {
            Err(e) => app.say(e),
            Ok(Plan::Read(args)) => start(app, fleet, args, None),
            Ok(Plan::DryRun(dry, real)) => start(app, fleet, dry, Some(real)),
            Ok(Plan::Write(args)) => {
                app.mode = Mode::Confirm(format!("run agent-fleet {text}?"), Pending::Run(args))
            }
        },
    }
}

/// Handles a key in the normal mode. `false` quits.
async fn key(app: &mut App, code: KeyCode, fleet: &impl Fleet) -> bool {
    match code {
        KeyCode::Char('q') => return false,
        KeyCode::Char('?') => app.mode = Mode::Help,
        KeyCode::Down | KeyCode::Char('j') => app.select(1),
        KeyCode::Up | KeyCode::Char('k') => app.select(-1),
        KeyCode::PageDown => app.select(10),
        KeyCode::PageUp => app.select(-10),
        KeyCode::Char('r') => {
            app.loaded = None;
            app.rules.again();
        }
        KeyCode::Right | KeyCode::Char('l') => app.turn(app.tab.further(1)),
        KeyCode::Left | KeyCode::Char('h') => app.turn(app.tab.further(PAGES.len() - 1)),
        KeyCode::Tab => app.turn(app.tab.beside(1)),
        KeyCode::BackTab => {
            let lists = PAGES[app.tab.page()].lists.len();
            app.turn(app.tab.beside(lists - 1));
        }
        KeyCode::Char(c @ '1'..='9') => {
            if let Some(p) = PAGES.iter().find(|p| p.number == c) {
                app.turn(p.lists[0]);
            }
        }
        KeyCode::Enter if app.tab == Tab::Findings => jump(app),
        KeyCode::Enter if app.tab == Tab::Inbox => match entries(app).into_iter().nth(app.at()) {
            Some(Entry::Question(item)) => question::open(app, *item),
            Some(Entry::Goal(_)) => app.say(ANSWER_THERE),
            Some(Entry::Proposal(p)) => {
                let whole = p.whole(Utc::now());
                app.mode = Mode::Output(whole, 0);
            }
            None => {}
        },
        KeyCode::Enter if matches!(app.tab, Tab::Agents | Tab::Tasks) => {
            going(app, 'p', fleet).await
        }
        KeyCode::Enter if app.tab == Tab::Rules => open_rules(app),
        KeyCode::Enter if app.tab == Tab::Goals => {
            if let Some(goal) = app.chosen() {
                app.go(Tab::Inbox, None, Some(goal));
            }
        }
        KeyCode::Esc => {
            app.back();
        }
        KeyCode::Char(c) => action(app, c, fleet).await,
        _ => {}
    }
    true
}

/// The row a finding is about, on the first tab that has one.
fn about(app: &App, f: &Finding) -> Option<(Tab, String)> {
    let subject = f.subject.split(" + ").next().unwrap_or_default();
    [Tab::Agents, Tab::Worktrees, Tab::Resources]
        .into_iter()
        .find(|tab| app.ids(*tab).iter().any(|id| id == subject))
        .map(|tab| (tab, subject.to_string()))
}

/// The processes `K` ends for a finding, on `host`; else why it ends none.
fn to_kill(f: &Finding, host: &str) -> Result<Vec<u32>, String> {
    let Some((_, by, pids)) = f.kill().filter(|_| matches!(f.kind, "hung" | "orphan")) else {
        return Err("only a hung or orphaned process finding may be killed here".into());
    };
    let on = f.subject.split_once(':').map_or("", |(h, _)| h);
    if by == Kill::Person {
        let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
        return Err(format!(
            "The fleet may not stop it. A person can, on {on}: kill {}",
            pids.join(" ")
        ));
    }
    match on {
        on if on != host => Err(format!("those run on {on}; kill them there")),
        _ => Ok(pids),
    }
}

/// From a finding to the agent or worktree it is about.
fn jump(app: &mut App) {
    let Some(f) = app.found.get(app.at()) else {
        return;
    };
    match about(app, f) {
        Some((tab, id)) => {
            app.go(tab, Some(&id), None);
        }
        None => app.say("It is about nothing in these tabs."),
    }
}

/// The limit the chosen row of Resources is about.
fn limit_at(app: &App) -> Option<&crate::event::ResourceLimit> {
    let at = app.at().checked_sub(app.state.resources.len())?;
    app.state.limits.values().nth(at)
}

/// What a blocked task waits on, first of all.
fn blocker_of<'a>(app: &'a App, task: &str) -> Option<&'a str> {
    let mut all = app.state.blockers.iter();
    let found = all.find(|(_, b)| b.task.as_deref() == Some(task));
    found.map(|(id, _)| id.as_str())
}

/// What a removed folder left running on `host`, for the chosen worktree; else why `K` ends
/// nothing there. `agent-fleet kill` judges each pid itself (#2714).
fn left_running<'a>(app: &'a App, host: &str) -> Result<&'a crate::event::WorktreeProcs, String> {
    let key = app.chosen().unwrap_or_default();
    let Some(p) = app.state.worktree_procs.get(&key).map(|p| &p.procs) else {
        return Err("nothing runs there".into());
    };
    if p.host != host {
        return Err(format!("those run on {}; kill them there", p.host));
    }
    if !matches!(Path::new(&p.path).try_exists(), Ok(false)) {
        return Err("its folder is still there: K kills only what a removed folder left".into());
    }
    Ok(p)
}

/// The chosen task failed: it stands on the list of its goal, and nothing more is done to it.
fn has_failed(app: &App) -> bool {
    let task = app.chosen().and_then(|id| app.state.tasks.get(&id));
    app.tab == Tab::Tasks && task.is_some_and(|t| t.state() == TaskState::Failed)
}

async fn action(app: &mut App, c: char, fleet: &impl Fleet) {
    let at = app.at();
    match (app.tab, c) {
        // Opens the question with the field of its approval, where it has one.
        (Tab::Inbox, 'A') => match entries(app).into_iter().nth(at) {
            Some(Entry::Question(item)) if question::takes_approval(&item.ask) => {
                question::open(app, *item);
                question::key(app, KeyCode::Char('A'));
            }
            Some(Entry::Goal(_)) => app.say(ANSWER_THERE),
            Some(Entry::Question(_) | Entry::Proposal(_)) | None => {}
        },
        (Tab::Agents, 'm') => {
            if let Some(agent) = app.chosen() {
                app.mode = Mode::Input(Input::Tell(agent.clone()), String::new());
            }
        }
        (Tab::Agents, 'R' | 'H') => {
            if let Some(agent) = app.chosen() {
                let a = short(&agent);
                command(
                    app,
                    &if c == 'R' {
                        format!("role {a} ")
                    } else {
                        format!("handoff {a} --to ")
                    },
                );
            }
        }
        (Tab::Goals, 'L') => {
            if let Some(goal) = app.chosen() {
                command(app, &format!("goal give {goal} "));
            }
        }
        (Tab::Tasks, 'n') => command(app, "task add "),
        (Tab::Tasks, 'a' | 'b' | 'B' | 'w' | 'W' | 'd' | 'x' | 'u') if has_failed(app) => {
            app.say("This task has failed: n adds a new one.");
        }
        (Tab::Tasks, 'a' | 'b' | 'B' | 'w' | 'W') => {
            let chosen = app.chosen();
            let Some((task, t)) = chosen.and_then(|id| app.state.tasks.get_key_value(&id)) else {
                return;
            };
            let blocker = blocker_of(app, task);
            let line = match c {
                'a' => format!("task add {task} --to "),
                'b' => format!("block {task} "),
                'w' => format!("dep add {task} "),
                'W' => match t.blocked_by.iter().next() {
                    Some(on) => format!("dep rm {task} {on}"),
                    None => return app.say("it waits for no task"),
                },
                _ => match blocker {
                    Some(b) => format!("unblock {b} --note "),
                    None => return app.say("no blocker on it"),
                },
            };
            command(app, &line);
        }
        (Tab::Findings, 'K') => {
            let Some(f) = app.found.get(at) else {
                return;
            };
            match to_kill(f, &fleet.host()) {
                Ok(pids) => app.mode = ask_kill(&pids, ""),
                Err(why) => app.say(why),
            }
        }
        (Tab::Resources, 'L') => command(app, "resource limit "),
        (Tab::Resources, 'U') => {
            let Some(l) = limit_at(app) else {
                return app.say("Choose a limit first.");
            };
            let args = ["resource", "unlimit", &l.name, "--host", &l.host].map(str::to_string);
            app.mode = Mode::Confirm(
                format!("remove the limit {} on {}?", l.name, l.host),
                Pending::Run(args.to_vec()),
            );
        }
        (Tab::Tasks, 'd' | 'x' | 'u') => {
            let chosen = app.chosen();
            let Some((task, t)) = chosen.and_then(|id| app.state.tasks.get_key_value(&id)) else {
                return;
            };
            let (task, attempt) = (task.clone(), t.attempt().map(str::to_string));
            let (body, verb) = match c {
                'd' => (
                    Known::TaskState(TaskStateChanged {
                        state: TaskState::Completed,
                        reason: None,
                    }),
                    "mark done",
                ),
                'x' => (
                    Known::TaskState(TaskStateChanged {
                        state: TaskState::Canceled,
                        reason: None,
                    }),
                    "cancel",
                ),
                _ => (
                    Known::TaskUnassigned(TaskUnassigned { reason: None }),
                    "release",
                ),
            };
            app.mode = Mode::Confirm(
                format!("{verb} {task}?"),
                Pending::Task(task, Box::new(body), verb, attempt),
            );
        }
        (Tab::Worktrees, 'K') => match left_running(app, &fleet.host()) {
            Ok(p) => {
                let what = format!(" ({}, in {})", p.names.join(", "), home(&p.path));
                app.mode = ask_kill(&p.pids, &what);
            }
            Err(why) => app.say(why),
        },
        (Tab::Worktrees, 'x') => {
            let Some(key) = app.worktree_keys().get(at).cloned() else {
                return;
            };
            let Some(w) = app.state.worktrees.get(&key) else {
                return;
            };
            let st = &w.state;
            if st.host != fleet.host() {
                return app.say(format!("that worktree is on {}", st.host));
            }
            if st.path == st.repo {
                return app.say("a main checkout is never removed");
            }
            if agent_in(app, &st.host, &st.path) {
                return app.say("an agent works there");
            }
            if let Some(r) = &app.removal {
                let busy = format!("still busy: {}", r.label());
                return app.say(busy);
            }
            let r = Removal {
                at: app.on,
                repo: st.repo.clone(),
                path: st.path.clone(),
                step: Step::Check,
            };
            begin(app, r);
        }
        (_, ':') => command(app, ""),
        (_, 'S') => command(app, "spawn "),
        (_, 'c') => command(app, "tell coordinator NOTE tui "),
        (_, 'O') => match app.last.clone() {
            Some(out) => app.mode = Mode::Output(out, 0),
            None => app.say("no command has run yet"),
        },
        _ => {}
    }
}

/// `agent-fleet kill <pids>`, waiting for `y`: the only way the screen ends a process. `what`
/// follows the command in the question only.
fn ask_kill(pids: &[u32], what: &str) -> Mode {
    let mut args = vec!["kill".to_string()];
    args.extend(pids.iter().map(u32::to_string));
    Mode::Confirm(
        format!(
            "agent-fleet {}{what}? (it checks again and may refuse)",
            args.join(" ")
        ),
        Pending::Run(args),
    )
}

async fn act(fleet: &impl Fleet, pending: Pending) -> String {
    match pending {
        Pending::Task(task, body, verb, attempt) => match fleet.task(&task, *body, attempt).await {
            Ok(id) => format!("{verb}: {id}"),
            Err(e) => format!("{verb} failed: {e:#}"),
        },
        Pending::Run(_) => unreachable!("runs in the background"),
        Pending::Remove(_) => unreachable!("runs between keys"),
    }
}

/// Removes the worktree at `path` of the checkout `repo`: by the repository's own script
/// (`retire::caller_script`), else `sweep::remove_tree`, which refuses uncommitted or untracked
/// files and takes a tree with clean, pushed submodules. `machine`: the instance's config dir.
/// Ok: the tree is gone, with what could not be done after. `Err` is the line to show.
pub async fn retire(
    repo: &str,
    path: &str,
    machine: Option<&Path>,
) -> std::result::Result<Option<String>, NotRemoved> {
    let refused = |why: String| Keep::plain(format!("refused: {why}"));
    // Locked, and refused over real uncommitted changes, as every other removal (#120).
    let script = crate::retire::caller_script(Path::new(repo), machine).map_err(refused)?;
    let base = crate::fleet_config::load_in(Path::new(repo), machine)
        .map_or_else(|_| "origin/main".into(), |(c, _)| c.base);
    let Some(held) = crate::retire::hold(
        Path::new(repo),
        path,
        &base,
        script.as_deref(),
        Duration::from_secs(30),
    )
    .await
    .map_err(refused)?
    else {
        return Ok(None);
    };
    if let Some(script) = script {
        return crate::retire::run_caller_script(Path::new(repo), path, &script, &held)
            .await
            .map_err(|n| NotRemoved {
                why: n.why.within("refused: "),
                ..n
            });
    }
    let tree = Path::new(path);
    let head = crate::sweep::git(tree, &["rev-parse", "HEAD"])
        .await
        .map_err(refused)?;
    crate::sweep::remove_tree(tree, head.trim())
        .await
        .map_err(|why| why.within("refused: "))?;
    Ok(None)
}

/// The outcome line of a removed worktree: when its branch still has an open PR, the line says
/// so, and the root coordinator is told the PR is a coordinator item now.
pub async fn removed_line(
    fleet: &impl Fleet,
    gh: &str,
    repo: &str,
    path: &str,
    branch: Option<&str>,
) -> String {
    let mut line = format!("removed {}", home(path));
    let Some(b) = branch else {
        return line;
    };
    match crate::orphanpr::retire_note(gh, repo, b).await {
        Ok(None) => {}
        Err(e) => line += &format!("; PR check failed: {e:#}"),
        Ok(Some((_, note))) => {
            line += &format!("; {note}");
            let root = fleet
                .snapshot()
                .await
                .map(|(s, _)| crate::orphanpr::root_of(&s));
            line += &match root {
                Ok(Some(root)) => match fleet.tell(&root, &format!("{b} retired: {note}")).await {
                    Ok(_) => " (coordinator told)".to_string(),
                    Err(e) => format!(" (tell failed: {e:#})"),
                },
                Ok(None) => " (no root coordinator to tell)".into(),
                Err(e) => format!(" (tell failed: {e:#})"),
            };
        }
    }
    line
}

async fn focus(fleet: &impl Fleet, id: &str, host: &str, pane: Option<&str>) -> String {
    if host != fleet.host() {
        return format!("{} runs on {host}", short(id));
    }
    // A pane id is herdr's per session: another session's agent is not this socket's pane.
    let session = id.strip_prefix("agent:").and_then(|r| r.split('/').nth(1));
    if let (Some(s), Some(here)) = (
        session,
        crate::agent_id::session_here(|k| std::env::var(k).ok()),
    ) && s != here
    {
        return format!(
            "{} runs in herdr session {s}; focus it from there",
            short(id)
        );
    }
    let (Some(pane), Some(sock)) = (pane, std::env::var_os("HERDR_SOCKET_PATH")) else {
        return "focus works from inside the agent's herdr session".into();
    };
    let target = serde_json::json!({ "target": pane });
    match crate::mux::herdr_call(&crate::mux::Mux::herdr(&sock), "agent.focus", target).await {
        Ok(_) => format!("focused {}", short(id)),
        Err(e) => format!("focus failed: {e:#}"),
    }
}

fn draw<F: Fleet>(f: &mut Frame, app: &App, fleets: &[F], now: DateTime<Utc>) {
    let on = app.label(fleets[app.on].instance());
    app.screen.set(Some((f.area().width, f.area().height)));
    match &app.open {
        Some(o) => question::draw_open(f, app, o, &on, now),
        None => draw_tabs(f, app, &on, &fleets[app.on], now),
    }
    match &app.mode {
        Mode::Help => help(f),
        Mode::Output(out, scroll) => output(f, out, *scroll),
        _ => {}
    }
}

/// The lines under the tabs: what is asked or typed, else what just happened, and the keys.
fn foot(app: &App, on: &str, host: &str, width: usize) -> Vec<Line<'static>> {
    match &app.mode {
        Mode::Confirm(q, _) => {
            let mut line = vec![Span::styled(format!("{on}{q}   "), waits())];
            line.extend(keys_line(&[("y", "yes"), ("any other key:", "no")]).spans);
            vec![Line::from(line)]
        }
        Mode::Input(what, buf) => {
            let (prompt, keys) = match what {
                Input::Tell(agent) => (
                    format!("tell {}: ", short(agent)),
                    vec![("Enter", "check and send"), ("Esc", "cancel")],
                ),
                Input::Command => (
                    ":".to_string(),
                    vec![("Tab", "complete"), ("Enter", "run"), ("Esc", "cancel")],
                ),
            };
            let note = app.note.as_ref().filter(|_| matches!(what, Input::Command));
            let mut lines = vec![Line::from(vec![
                Span::styled(format!("{on}{prompt}"), Style::new().bold()),
                Span::raw(buf.clone()),
                Span::styled("█", dim()),
            ])];
            lines.extend(note.map(|(n, _)| Line::raw(n.clone())));
            if let (Input::Command, Some(g)) = (what, to_lead(app, buf)) {
                lines.extend(leads_line(app, g, width));
            }
            lines.push(keys_line(&keys));
            lines
        }
        _ => {
            let mut lines = Vec::new();
            if !app.jobs.is_empty() {
                lines.push(Line::raw(format!("running: {}", app.jobs.join(" · "))));
            }
            lines.extend(app.fresh_note().map(|n| Line::raw(n.to_string())));
            lines.push(footer(app, host, width));
            lines
        }
    }
}

fn draw_tabs(f: &mut Frame, app: &App, on: &str, fleet: &impl Fleet, now: DateTime<Utc>) {
    let area = f.area();
    let width = area.width as usize;
    let mut top: Vec<Line> = (headline(app, fleet.instance()).iter())
        .flat_map(|l| wrap(l, width, 0))
        .collect();
    top.extend(strip(app, width));
    if let Some(w) = &app.warn {
        top.extend(
            wrap(&Line::styled(w.clone(), waits()), width, 0)
                .into_iter()
                .take(2),
        );
    }
    top.extend(tab_lines(app, width));
    top.push(Line::raw(""));
    let mut low = vec![rule(width, "")];
    let under = foot(app, on, &fleet.host(), width);
    low.extend(under.iter().flat_map(|l| wrap(l, width, 0)));
    let most = (area.height as usize / 3).max(3);
    low.truncate(most);

    let (header, widths, rows, about) = match app.tab {
        Tab::Inbox => inbox(app, now, area.width),
        Tab::Goals => goals(app, now, area.width),
        Tab::Agents => agents(app, now, area.width),
        Tab::Worktrees => worktrees(app, now),
        Tab::Tasks => tasks(app, now, area.width),
        Tab::Rules => rules(app, area.width),
        Tab::Findings => found(app, &fleet.host(), fleet.instance(), area.width),
        Tab::Resources => resources(app, now, area.width),
        Tab::Machines => machines(app, now, area.width),
        Tab::Flow => flow(app),
        Tab::Usage => usage(app, now),
    };
    // Names between the rows: none is a row of `ids`, so none can be chosen and no key reaches one.
    let mut rows = rows;
    let names = groups(app);
    let shown_at = |at: usize| at + names.iter().filter(|(before, _)| *before <= at).count();
    for (at, name) in names.iter().rev() {
        let name = Cell::from(name.clone()).style(Style::new().bold());
        rows.insert(*at, Row::new(vec![name]));
    }
    let titled = usize::from(header.iter().any(|h| !h.is_empty()));
    let left = (area.height).saturating_sub((top.len() + low.len()) as u16);
    // These give what is below all that the list does not need, and half at the least.
    let list = match app.tab {
        Tab::Inbox | Tab::Rules => ((rows.len().max(1) + titled + 1) as u16).min(left / 2),
        _ => left - (left / 3).max(7).min(left / 2),
    };
    let [head, table, detail, bottom] = Layout::vertical([
        Constraint::Length(top.len() as u16),
        Constraint::Length(list),
        Constraint::Min(0),
        Constraint::Length(low.len() as u16),
    ])
    .areas(area);
    f.render_widget(Paragraph::new(top), head);
    let empty = rows.is_empty();
    let (mut above, mut below) = (0, 0);
    // The sessions outside the fleet go right under the agents, apart from the table: no
    // row of theirs can be selected, so no key reaches one.
    let group = match app.tab {
        // The table keeps its header and three rows.
        Tab::Agents => outside_group(&app.state, now, table.width, table.height.saturating_sub(4)),
        _ => Vec::new(),
    };
    let mut table = table;
    if !group.is_empty() {
        let height = group.len() as u16;
        let own = (rows.len().max(1) as u16 + 1).min(table.height.saturating_sub(height));
        let under = Rect {
            y: table.y + own,
            height,
            ..table
        };
        f.render_widget(Paragraph::new(group), under.intersection(table));
        table.height = own;
    }
    // The chosen row is the terminal's own two colours, swapped, whatever its cells have.
    let chosen = Style::new()
        .fg(Color::Reset)
        .bg(Color::Reset)
        .remove_modifier(Modifier::DIM)
        .reversed()
        .bold();
    if empty {
        let said = no_rules(app).unwrap_or_else(|| nothing(app).to_string());
        f.render_widget(Paragraph::new(said).wrap(Wrap { trim: true }), table);
    } else {
        let mut t = Table::new(rows, widths);
        if titled > 0 {
            t = t.header(Row::new(header).style(dim()));
        }
        let t = t.row_highlight_style(chosen).highlight_symbol("› ");
        let mut ts = app.tables[app.tab as usize].clone();
        ts.select(ts.selected().map(shown_at));
        f.render_stateful_widget(t, table, &mut ts);
        let end = ts.offset() + (table.height as usize).saturating_sub(titled);
        let places = (0..app.rows()).map(shown_at);
        above = places.clone().filter(|at| *at < ts.offset()).count();
        below = places.filter(|at| *at >= end).count();
    }
    let mut more = Vec::new();
    if above > 0 {
        more.push(format!("{above} more above ↑"));
    }
    if below > 0 {
        more.push(format!("{below} more below ↓"));
    }
    let mut text: Vec<Line> = (about.iter()).flat_map(|l| wrap(l, width, 0)).collect();
    let room = (detail.height as usize).saturating_sub(1);
    if text.len() > room {
        low[0] = rule(width, "more below ↓");
    }
    text.insert(0, rule(width, &more.join("   ")));
    f.render_widget(Paragraph::new(text), detail);
    f.render_widget(Paragraph::new(low), bottom);
}

/// A line across the screen; at its right end, what of the part over it does not fit.
fn rule(width: usize, more: &str) -> Line<'static> {
    let more = match cells_of(more) + 2 {
        n if n > 2 && n < width => format!(" {more} "),
        _ => String::new(),
    };
    let line = "─".repeat(width.saturating_sub(cells_of(&more)));
    Line::from(vec![Span::styled(line, dim()), Span::raw(more)])
}

type View<'a> = (
    Vec<&'static str>,
    Vec<Constraint>,
    Vec<Row<'a>>,
    Vec<Line<'a>>,
);

fn worktrees(app: &App, now: DateTime<Utc>) -> View<'_> {
    let s = &app.state;
    let busy = |key: &str| {
        s.agents
            .iter()
            .filter(|(_, a)| worktree_of(s, a).is_some_and(|(k, _)| k == key))
            .map(|(id, _)| short(id).to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let keys = app.worktree_keys();
    let rows = keys
        .iter()
        .map(|key| {
            let procs = s.worktree_procs.get(key).map(|p| p.procs.clone());
            let ran = procs
                .as_ref()
                .map_or(String::new(), |p| format!("{} · {}", p.procs, mb(p.rss_kb)));
            match s.worktrees.get(key) {
                Some(w) => {
                    let st = &w.state;
                    let n =
                        |v: u32, c: Color| {
                            Cell::from(if v > 0 { v.to_string() } else { "·".into() })
                                .fg(if v > 0 { c } else { Color::Reset })
                        };
                    Row::new(vec![
                        Cell::from(st.branch.clone().unwrap_or_else(|| "(detached)".into())),
                        Cell::from(busy(key)),
                        n(st.unpushed, Color::Yellow),
                        n(st.dirty, Color::Yellow),
                        Cell::from(ran),
                        Cell::from(ago(now, st.last_commit)),
                        Cell::from(home(&st.path)),
                    ])
                }
                None => {
                    let p = procs
                        .unwrap_or_else(|| unreachable!("orphan keys come from worktree_procs"));
                    Row::new(vec![
                        Cell::from("worktree gone").fg(Color::Yellow),
                        Cell::from(""),
                        Cell::from("—"),
                        Cell::from("—"),
                        Cell::from(ran).fg(Color::Yellow),
                        Cell::from("—"),
                        Cell::from(home(&p.path)),
                    ])
                }
            }
        })
        .collect();
    let about = keys.get(app.at()).map_or(vec![], |key| {
        let mut l = Vec::new();
        if let Some(w) = s.worktrees.get(key) {
            let st = &w.state;
            l.push(Line::from(vec![
                Span::styled(home(&st.path), Style::new().bold()),
                Span::raw(format!(
                    "  {} at {} · repo {} · changed {} ago",
                    st.branch.as_deref().unwrap_or("detached"),
                    &st.head[..st.head.len().min(8)],
                    home(&st.repo),
                    ago(now, w.since)
                )),
            ]));
            if !st.files.is_empty() {
                let shown: Vec<&str> = st.files.iter().take(6).map(String::as_str).collect();
                l.push(Line::raw(format!(
                    "{} files: {}",
                    st.files.len(),
                    shown.join(", ")
                )));
            }
        }
        if let Some(p) = s.worktree_procs.get(key) {
            let pids: Vec<String> = p.procs.pids.iter().map(u32::to_string).collect();
            l.push(Line::raw(format!(
                "runs {} ({}): {}, {}% CPU · pids {}",
                p.procs.procs,
                p.procs.names.join(", "),
                mb(p.procs.rss_kb),
                p.procs.cpu_pct,
                pids.join(" ")
            )));
        }
        l.extend(finding_lines(app, key));
        l
    });
    (
        vec![
            "BRANCH", "AGENT", "UNPUSHED", "DIRTY", "RUNS", "COMMIT", "WORKTREE",
        ],
        vec![
            Constraint::Length(26),
            Constraint::Length(14),
            Constraint::Length(8),
            Constraint::Length(5),
            Constraint::Length(10),
            Constraint::Length(7),
            Constraint::Min(20),
        ],
        rows,
        about,
    )
}

/// Every number whole at 80 columns: the columns are as wide as what is in them, and only the
/// machine's name gives way.
fn machines(app: &App, now: DateTime<Utc>, width: u16) -> View<'_> {
    let gb = |b: u64| b as f64 / 1e9;
    let all: Vec<_> = (app.state.hosts.iter())
        .map(|(name, h)| {
            let load_bad = h.machine.as_ref().is_some_and(|m| {
                m.cores > 0
                    && m.load5 > crate::fleet_config::DEFAULT_MAX_LOAD_PER_CORE * m.cores as f64
            });
            let disk_bad = h.disk_total > 0
                && h.disk_free
                    < crate::fleet_config::disk_floor_bytes(
                        crate::fleet_config::DEFAULT_MIN_DISK_FREE_GB,
                    );
            let over = !h.pressure(&crate::state::Limits::default()).is_empty();
            let load = h.machine.as_ref().map_or(String::new(), |m| {
                let (one, five, fifteen) = (m.load1, m.load5, m.load15);
                format!("{one:.1}/{five:.1}/{fifteen:.1} · {}", m.cores)
            });
            let memory = h.machine.as_ref().map_or(String::new(), |m| {
                format!("{:.1}/{:.1} GB", gb(m.memory_used), gb(m.memory_total))
            });
            let disk = format!("{:.1}/{:.1} GB", gb(h.disk_free), gb(h.disk_total));
            let seen = age(now, h.ts);
            (name, [load, memory, disk, seen], load_bad, disk_bad, over)
        })
        .collect();
    let heads = ["LOAD · CORES", "MEMORY", "DISK FREE", "SEEN"];
    let columns: [u16; 4] = std::array::from_fn(|i| {
        let cells = all.iter().map(|(_, c, ..)| cells_of(&c[i]));
        cells.chain([cells_of(heads[i])]).max().unwrap_or(0) as u16
    });
    let over = 4;
    let room = left_of(width, &[&columns[..], &[over]].concat());
    let named = (all.iter()).map(|(name, ..)| cells_of(name));
    let room = room.min(named.max().unwrap_or(0).max(7));
    let yellow = |bad: bool| Style::new().fg(if bad { Color::Yellow } else { Color::Reset });
    let rows = (all.iter())
        .map(|(name, cells, load_bad, disk_bad, is_over)| {
            let [load, memory, disk, seen] = cells.clone();
            Row::new(vec![
                Cell::from(cut(name, room)),
                Cell::from(load).style(yellow(*load_bad)),
                Cell::from(memory),
                Cell::from(disk).style(yellow(*disk_bad)),
                Cell::from(seen),
                Cell::from(if *is_over { "OVER" } else { "" }).style(waits()),
            ])
        })
        .collect();
    let about = app
        .state
        .hosts
        .iter()
        .nth(app.at())
        .map_or(vec![], |(name, h)| {
            let mut l = vec![Line::from(vec![
                Span::styled(name.clone(), Style::new().bold()),
                Span::raw(format!(
                    "  reported {} ago · agents {} · commit {}",
                    ago(now, h.ts),
                    h.agents,
                    crate::update::short(h.commit.as_deref())
                )),
            ])];
            if let Some(m) = &h.machine {
                l.push(Line::raw(format!(
                    "load {:.1} {:.1} {:.1} on {} cores · memory {:.1}/{:.1} GB",
                    m.load1,
                    m.load5,
                    m.load15,
                    m.cores,
                    gb(m.memory_used),
                    gb(m.memory_total)
                )));
            }
            let pressure = h.pressure(&crate::state::Limits::default());
            if !pressure.is_empty() {
                l.push(Line::styled(
                    format!("over spawn limits: {}", pressure.join("; ")),
                    waits(),
                ));
            }
            if let Some(d) = &h.disk {
                l.push(Line::raw(format!(
                    "disk sampled {} ago{}",
                    ago(now, d.sampled_at),
                    d.breakdown_at
                        .map(|t| format!(" · breakdown {} ago", ago(now, t)))
                        .unwrap_or_default()
                )));
                for e in h.disk_breakdown(8) {
                    l.push(Line::raw(format!("  {e}")));
                }
            }
            l
        });
    (
        vec!["MACHINE", heads[0], heads[1], heads[2], heads[3], ""],
        ([room as u16].into_iter().chain(columns).chain([over]))
            .map(Constraint::Length)
            .collect(),
        rows,
        about,
    )
}

/// A process of another machine: what is said of it, and the command to run there. The command is
/// the plain `kill` where the fleet only reports it.
fn on_another(f: &Finding, host: &str, instance: &str) -> Option<Vec<Line<'static>>> {
    let (said, by, pids) = f.kill()?;
    let there = f.subject.split_once(':').map_or("", |(h, _)| h);
    if !matches!(f.kind, "hung" | "orphan") || there == host {
        return None;
    }
    let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
    let pids = pids.join(" ");
    let (said, run) = match by {
        Kill::Person => (&*f.detail, format!("`kill {pids}`")),
        _ => (
            said,
            crate::client::in_fleet(&format!("`agent-fleet kill {pids}`"), instance),
        ),
    };
    let run = Line::from(commands(&format!("On {there}, run {run}")));
    Some(vec![Line::raw(flat(said)), run])
}

/// `words` with the commands in it, between backticks, heavier.
fn commands(words: &str) -> Vec<Span<'static>> {
    let part = |(i, part): (usize, &str)| match i % 2 {
        0 => Span::raw(part.to_string()),
        _ => Span::styled(part.to_string(), Style::new().bold()),
    };
    words.split('`').enumerate().map(part).collect()
}

/// What only the person can do about a finding.
fn what_to_do(words: &str) -> Line<'static> {
    let mut l = Line::from("What to do: ".bold());
    l.extend(commands(words));
    l
}

fn found<'a>(app: &'a App, host: &str, instance: &str, width: u16) -> View<'a> {
    // The longest kind on the list, up to the longest that is only the person's to fix.
    let most = (app.found.iter())
        .map(|f| cells_of(f.kind))
        .max()
        .unwrap_or(0);
    let kind = most.clamp(4, 20);
    let rest = (width as usize).saturating_sub(kind + 4);
    let subject = rest * 2 / 5;
    let rows = app
        .found
        .iter()
        .map(|f| {
            Row::new(vec![
                Cell::from(cut(f.kind, kind)).style(kind_style(f)),
                Cell::from(cut(&home(&f.subject), subject)),
                Cell::from(cut(&f.detail, rest - subject)),
            ])
        })
        .collect();
    let about = app.found.get(app.at()).map_or(vec![], |f| {
        let mut l = vec![Line::styled(
            format!("{} · {}", f.kind, home(&f.subject)),
            Style::new().bold(),
        )];
        l.extend(f.what_to_do().map(what_to_do));
        if f.kind == "bug" {
            l.push(Line::raw("Report it on the board: o"));
        }
        l.extend(match on_another(f, host, instance) {
            Some(lines) => lines,
            None => vec![Line::raw(flat(&f.detail))],
        });
        // What `agent-fleet proc` says of each pid the finding names; with no process
        // table, `None` start fails attempt-scoped verdicts closed.
        let host = f.subject.split_once(':').map_or("", |(h, _)| h);
        for pid in f.kill().map_or(vec![], |(_, _, pids)| pids) {
            let (verdict, why) = crate::watch::verdict_of(&app.state, host, pid, None, Utc::now());
            l.push(Line::styled(
                format!(
                    "proc {pid}: {verdict}{}",
                    why.map(|w| format!(": {w}")).unwrap_or_default()
                ),
                dim(),
            ));
        }
        l
    });
    (
        vec!["KIND", "SUBJECT", "DETAIL"],
        vec![
            Constraint::Length(kind as u16),
            Constraint::Length(subject as u16),
            Constraint::Min(8),
        ],
        rows,
        about,
    )
}

fn resources(app: &App, now: DateTime<Utc>, width: u16) -> View<'_> {
    // The queue's words need about 24 cells.
    let holder = (width as usize).saturating_sub(24 + 7 + 24 + 5).max(16);
    let s = &app.state;
    let mut rows: Vec<Row> = s
        .resources
        .iter()
        .map(|(key, r)| {
            let (by, age) = r
                .holder
                .as_ref()
                .map_or(("free".into(), String::new()), |h| {
                    let what = h.scope.clone().unwrap_or_else(|| format!("pid {}", h.pid));
                    let wt = h
                        .cwd
                        .as_deref()
                        .map_or("", |c| c.rsplit('/').next().unwrap_or(c));
                    (format!("{what} · {wt}"), ago(now, h.since))
                });
            let queue = match r.waiting.first() {
                None => String::new(),
                Some(w) => format!(
                    "{} waiting, first {} ago",
                    r.waiting.len(),
                    ago(now, w.since)
                ),
            };
            Row::new(vec![
                Cell::from(home(key)),
                Cell::from(cut(&by, holder)),
                Cell::from(age),
                Cell::from(queue).fg(if r.waiting.is_empty() {
                    Color::Reset
                } else {
                    Color::Yellow
                }),
            ])
        })
        .collect();
    rows.extend(s.limits.iter().map(|(key, l)| {
        let until = l.until.map_or(String::new(), |u| {
            if now >= u {
                "expired".to_string()
            } else {
                let u = u.with_timezone(&chrono::Local);
                let today = u.date_naive() == now.with_timezone(&chrono::Local).date_naive();
                format!("→{}", u.format(if today { "%H:%M" } else { "%b%d" }))
            }
        });
        Row::new(vec![
            Cell::from(home(key)),
            Cell::from(cut(
                &format!("limit: at most {} of {}", l.max, l.resources.join(" / ")),
                holder,
            )),
            Cell::from(until).style(dim()),
            Cell::from(String::new()),
        ])
    }));
    rows.extend(s.quotas.iter().map(|(key, q)| {
        let windows = q
            .windows
            .iter()
            .map(|w| format!("{} {:.0}%", w.name, w.used_pct))
            .collect::<Vec<_>>()
            .join(" · ");
        Row::new(vec![
            Cell::from(key.clone()),
            Cell::from(if q.exhausted_at(now) {
                format!("EXHAUSTED · {windows}")
            } else {
                windows
            })
            .fg(if q.exhausted_at(now) {
                Color::Yellow
            } else {
                Color::Reset
            }),
            Cell::from(ago(now, q.read_at)),
            Cell::from(q.plan.clone().unwrap_or_default()).style(dim()),
        ])
    }));
    let at = app.at();
    let quotas_at = at.saturating_sub(s.resources.len() + s.limits.len());
    let about = if let Some((key, q)) = s.quotas.iter().nth(quotas_at)
        && at >= s.resources.len() + s.limits.len()
    {
        let mut lines = vec![Line::styled(key.clone(), Style::new().bold())];
        for w in &q.windows {
            let resets = w.resets_at.map_or(String::new(), |r| {
                format!(", resets {}", crate::ui::at(now, r))
            });
            lines.push(Line::raw(format!(
                "{}: {:.0}% used{resets}",
                w.name, w.used_pct
            )));
        }
        lines.push(Line::raw(format!(
            "plan {} · read {} ago{}",
            q.plan.as_deref().unwrap_or("-"),
            ago(now, q.read_at),
            if q.exhausted_at(now) {
                " · EXHAUSTED"
            } else {
                ""
            }
        )));
        lines.extend(finding_lines(app, key));
        lines
    } else if let Some((key, r)) = s.resources.iter().nth(at) {
        let mut lines = vec![Line::styled(home(key), Style::new().bold())];
        match &r.holder {
            Some(h) => lines.push(Line::raw(format!("held by {}", crate::ui::hold(now, h)))),
            None => lines.push(Line::raw("free")),
        }
        for (i, w) in r.waiting.iter().enumerate() {
            lines.push(Line::raw(format!(
                "  {}. {}",
                i + 1,
                crate::ui::hold(now, w)
            )));
        }
        lines.extend(finding_lines(app, key));
        lines
    } else if let Some((key, l)) = s.limits.iter().nth(at - s.resources.len()) {
        let mut lines = vec![
            Line::styled(home(key), Style::new().bold()),
            Line::raw(format!("at most {} of {}", l.max, l.resources.join(" / "))),
            Line::raw(l.until.map_or("no expiry".to_string(), |u| {
                if now >= u {
                    format!("expired at {}", crate::ui::at(now, u))
                } else {
                    format!("until {}", crate::ui::at(now, u))
                }
            })),
        ];
        for name in &l.resources {
            let Some(r) = s.resources.get(&worktree_key(&l.host, name)) else {
                continue;
            };
            if let Some(h) = &r.holder {
                lines.push(Line::raw(format!(
                    "{name}: held by {} · {} waiting",
                    crate::ui::hold(now, h),
                    r.waiting.len()
                )));
            }
        }
        lines.extend(finding_lines(app, key));
        lines
    } else {
        vec![]
    };
    (
        vec!["RESOURCE", "HOLDER", "FOR", "QUEUE"],
        vec![
            Constraint::Length(24),
            Constraint::Length(holder as u16),
            Constraint::Length(7),
            Constraint::Min(20),
        ],
        rows,
        about,
    )
}

/// The pull requests that wait for a review, the oldest first.
fn flow_rows(app: &App) -> Vec<(&String, &crate::flow::Waiting)> {
    let mut all: Vec<_> = (app.flow.iter())
        .flat_map(|(p, f)| f.waiting.iter().map(move |w| (p, w)))
        .collect();
    all.sort_by_key(|(_, w)| std::cmp::Reverse(w.age_s));
    all
}

fn flow_id(project: &str, w: &crate::flow::Waiting) -> String {
    format!("{project}#{}", w.pr)
}

/// One row per PR waiting for a review, oldest first; the pane summarises each project.
fn flow(app: &App) -> View<'_> {
    let age = |s: i64| match s {
        s if s < 3600 => format!("{}m", s / 60),
        s => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    };
    let waits = flow_rows(app);
    let rows = waits
        .iter()
        .map(|(p, w)| {
            let color = if w.state == "InReview" {
                Color::Reset
            } else {
                Color::Yellow
            };
            Row::new(vec![
                Cell::from(p.to_string()),
                Cell::from(format!("#{}", w.pr)),
                Cell::from(w.state.clone()).fg(color),
                Cell::from(age(w.age_s)),
                Cell::from(w.why.clone().unwrap_or_default()),
            ])
        })
        .collect();
    let about = app
        .flow
        .iter()
        .map(|(p, f)| {
            let time = |min: u64| match min {
                min if min < 120 => format!("{min} min"),
                min => format!("{} h", (min + 30) / 60),
            };
            let said = match &f.lead_min {
                d if d.n == 0 => "nothing merged in 7 days".into(),
                d => format!(
                    "From ready to merged: half within {}, nine of ten within {}",
                    time(d.p50),
                    time(d.p90)
                ),
            };
            Line::raw(format!("{p}: {said}"))
        })
        .collect();
    (
        vec!["PROJECT", "PR", "STATE", "WAITING", "WHY NO REVIEWER"],
        vec![
            Constraint::Length(28),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Min(20),
        ],
        rows,
        about,
    )
}

/// The agents with a usage sample, the heaviest resident memory first: the Usage tab's rows.
fn usage_agents(s: &State) -> Vec<(&String, &crate::state::Agent)> {
    let mut v: Vec<_> = s.agents.iter().filter(|(_, a)| a.usage.is_some()).collect();
    v.sort_by_key(|(_, a)| std::cmp::Reverse(a.usage.as_ref().and_then(|u| u.rss_kb)));
    v
}

/// What each agent's process tree holds (#245), the heaviest first; the detail line is its host's
/// totals and disk share. `agent-fleet top` has the per-kind breakdown, which needs the live
/// process table.
fn usage(app: &App, now: DateTime<Utc>) -> View<'_> {
    let s = &app.state;
    let rows = usage_agents(s)
        .into_iter()
        .filter_map(|(id, a)| {
            let u = a.usage.as_ref()?;
            let heavy = u.rss_kb.is_some_and(|r| r >= crate::doctor::HEAVY_RSS_KB);
            Some(Row::new(vec![
                Cell::from(short(id).to_string()),
                Cell::from(a.host.clone()),
                Cell::from(u.rss_kb.map(mb).unwrap_or_default()).fg(if heavy {
                    Color::Yellow
                } else {
                    Color::Reset
                }),
                Cell::from(u.cpu_pct.map(|c| format!("{c}%")).unwrap_or_default()),
                Cell::from(u.procs.map(|p| p.to_string()).unwrap_or_default()),
                Cell::from(ago(now, u.ts)),
            ]))
        })
        .collect();
    let about = usage_agents(s).get(app.at()).map_or(vec![], |(id, a)| {
        let mut l = vec![Line::from(Span::styled((*id).clone(), Style::new().bold()))];
        if let Some(h) = s.hosts.get(&a.host) {
            let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
            if let Some(m) = &h.machine {
                l.push(Line::raw(format!(
                    "{}: load {:.1} {:.1} {:.1} · memory {:.1}/{:.1} GB · swap {:.1}/{:.1} GB",
                    a.host,
                    m.load1,
                    m.load5,
                    m.load15,
                    gb(m.memory_used),
                    gb(m.memory_total),
                    gb(m.swap_used),
                    gb(m.swap_total)
                )));
            }
            if h.disk_total > 0 {
                l.push(Line::raw(format!(
                    "disk {:.1}/{:.1} GB free",
                    gb(h.disk_free),
                    gb(h.disk_total)
                )));
            }
            if let Some(d) = crate::top::disk_by_agent(s, &a.host).get(*id) {
                l.push(Line::raw(format!(
                    "this agent's disk: {:.1} GB ({:.1}%)",
                    *d as f64 / (1u64 << 30) as f64,
                    *d as f64 * 100.0 / h.disk_total.max(1) as f64
                )));
            }
        }
        l
    });
    (
        vec!["AGENT", "HOST", "RSS", "CPU", "PROCS", "SAMPLED"],
        vec![
            Constraint::Length(30),
            Constraint::Length(16),
            Constraint::Length(8),
            Constraint::Length(7),
            Constraint::Length(7),
            Constraint::Min(8),
        ],
        rows,
        about,
    )
}

fn finding_lines<'a>(app: &'a App, subject: &str) -> Vec<Line<'a>> {
    app.findings_for(subject)
        .into_iter()
        .map(|f| {
            Line::from(vec![
                Span::styled(f.kind, kind_style(f)),
                Span::raw(format!(": {}", f.detail)),
            ])
        })
        .collect()
}

#[cfg(test)]
mod tests;
