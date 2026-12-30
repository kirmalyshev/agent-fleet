//! The board's Rules screen of one repository (#2823): who says yes to its merges and who
//! decides what. It reads what `agent-fleet repo rules` reads, from the repository's checkout on
//! this machine and the machine's own settings. Its one write is the person's answer to a
//! repository that asks for a softer mode: the machine's `[merge.repos."owner/repo"] mode`,
//! never a file of a repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use axum::Extension;
use axum::Json;
use axum::extract::{Query, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

pub(crate) mod save;

use super::super::{Scope, Shared, error, operator_only, reject};
use crate::decide::Who;
use crate::event::Event;
use crate::fleet_config::{Class, FleetConfig, MergeMode, Role, SetIn};
use crate::store::Store;

/// How long one reading is served again.
const KEPT: Duration = Duration::from_secs(60);

/// How long after its press a pull request the log does not know yet is said to wait: a tick
/// sees an open one within that.
const UNSEEN: TimeDelta = TimeDelta::minutes(10);

/// How long a pull request's end is said: a closed one, and a merged one whose value the default
/// branch does not say.
const SAID: TimeDelta = TimeDelta::hours(1);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Rules {
    project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<Mode>,
    /// The repository's own `mode`, looser than the person's, so it is not taken. Where the
    /// machine's section for the repository has a mode, the person has answered: asked again only
    /// after Save's yes to this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<&'static str>,
    /// The pull request the newest Save of the mode opened, while it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    waits: Option<Waits>,
    rows: Vec<Line>,
    /// Which model each role starts on. Empty without `[classes]`: the rules alone pick.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    models: Vec<Start>,
    /// What a role can be set to: the classes the machine's file has models of.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    choices: Vec<Choice>,
    writes: bool,
    /// Who is named to lead the project; read at every ask, so never stale.
    #[serde(rename = "projectLead", skip_serializing_if = "Option::is_none")]
    project_lead: Option<super::Lead>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Mode {
    word: &'static str,
    /// `repository` or `yours`.
    from: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Line {
    decision: &'static str,
    /// The key of `[decide]` its Save writes; none where nobody can change the row.
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<&'static str>,
    who: &'static str,
    source: &'static str,
    /// The hub computer's settings keep the row the person's: who decides it, once that line is
    /// gone, where no file says anything of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    elsewhere: Option<&'static str>,
    /// Giving it to the lead opens no pull request: the repository's file says so already.
    #[serde(rename = "noPull", skip_serializing_if = "std::ops::Not::not")]
    no_pull: bool,
    /// The pull request the newest Save of the row opened, while it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    waits: Option<Waits>,
}

/// A pull request a Save opened, and what the page says of it. What the log knows of it is all
/// that is asked: the forge is not.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Waits {
    number: u64,
    url: String,
    /// What the Save asked for: a mode's word, or `you` or `lead`.
    value: &'static str,
    /// `open`, `moved` (its head is no longer the one of the yes), `closed` or `merged`.
    is: &'static str,
    /// The mode in force does not let the fleet merge: the person does.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    mine: bool,
    /// A stricter mode, written to this computer at the press: it holds already.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    holds: bool,
    /// As [`crate::state::State::verdict_key`] writes it.
    #[serde(skip)]
    pr: String,
    /// The commit the person said yes to.
    #[serde(skip)]
    head: String,
    #[serde(skip)]
    pressed: DateTime<Utc>,
    /// The repository's file on the default branch, as this reading had it, says what was saved.
    #[serde(skip)]
    in_file: bool,
}

/// How the log has a pull request.
#[derive(Debug, Clone, PartialEq)]
enum Forge {
    Open { head: Option<String> },
    Closed(DateTime<Utc>),
    Merged(DateTime<Utc>),
    Unknown,
}

fn has_pull(state: &crate::state::State, pr: &str) -> Forge {
    use crate::event::PrPhase;
    use crate::pr_lifecycle::PrLifecycle;
    let ended = match state.prs.get(pr) {
        Some(PrLifecycle::Ended(e)) => Some(e),
        _ => None,
    };
    if let Some(e) = ended.filter(|e| !e.closed) {
        return Forge::Merged(e.at);
    }
    let Some(seen) = state.pr_states.get(pr) else {
        return ended.map_or(Forge::Unknown, |e| Forge::Closed(e.at));
    };
    match seen.state.state {
        PrPhase::Open | PrPhase::Draft => Forge::Open {
            head: seen.state.head.clone(),
        },
        PrPhase::Closed => Forge::Closed(seen.at),
        PrPhase::Merged => Forge::Merged(seen.at),
    }
}

impl Waits {
    /// What the page says of it now; `None`: nothing more. A merged one is said until the file
    /// says its value, so the row never shows the old word with nothing under it.
    fn says(&self, state: &crate::state::State, now: DateTime<Utc>) -> Option<&'static str> {
        match has_pull(state, &self.pr) {
            Forge::Open { head } => Some(match head {
                Some(h) if !crate::pr_lifecycle::same_sha(&h, &self.head) => "moved",
                _ => "open",
            }),
            Forge::Closed(at) => (!self.in_file && now - at < SAID).then_some("closed"),
            Forge::Merged(at) => (!self.in_file && now - at < SAID).then_some("merged"),
            Forge::Unknown => (now - self.pressed < UNSEEN).then_some("open"),
        }
    }
}

/// What the newest Save of one key asked for, and its pull request; no `key`: the merge mode's.
struct Waiting {
    key: Option<&'static str>,
    value: &'static str,
    waits: Waits,
}

/// The pull requests of `slug` that `log` has from the newest Save of each key, each with
/// whether the default branch says its value. A Save that opened none leaves none.
fn waiting(log: &[Event], slug: &str) -> Vec<Waiting> {
    save::newest_saves(log, slug)
        .into_iter()
        .filter_map(|s| {
            let (number, url) = s.pull?;
            Some(Waiting {
                key: s.key,
                value: s.value,
                waits: Waits {
                    number,
                    url,
                    value: s.value,
                    is: "open",
                    mine: false,
                    holds: false,
                    head: s.head,
                    pr: crate::state::State::verdict_key(slug, number),
                    pressed: s.at,
                    in_file: false,
                },
            })
        })
        .collect()
}

/// Marks each of `waiting` whose value the default branch of `checkout`, as last fetched, says.
fn mark_in_file(waiting: &mut [Waiting], machine: &Path, slug: &str, checkout: &Path) {
    let said = crate::decide::said(None, Some(checkout), true);
    let mode = (crate::merge::rules::modes(slug, checkout, machine).ok())
        .and_then(|m| m.theirs.as_deref().map(MergeMode::of));
    for w in waiting {
        w.waits.in_file = match w.key {
            Some(key) => said.repo_says(key, w.value),
            None => mode == Some(MergeMode::of(w.value)),
        };
    }
}

/// [`waiting`], marked. One that ended and whose value the checkout does not say yet: it is
/// fetched first, so this reading has a merge, or the value come in another way.
fn read_waiting(
    log: &[Event],
    ended: &dyn Fn(&str) -> bool,
    machine: &Path,
    slug: &str,
    checkout: &Path,
) -> Vec<Waiting> {
    let mut all = waiting(log, slug);
    if all.is_empty() {
        return all;
    }
    mark_in_file(&mut all, machine, slug, checkout);
    if (all.iter()).any(|w| !w.waits.in_file && ended(&w.waits.pr)) {
        // A fetch that fails leaves the line; [`SAID`] ends it.
        if save::fetch(checkout).is_ok() {
            mark_in_file(&mut all, machine, slug, checkout);
        }
    }
    all
}

impl Rules {
    /// Puts each of `waiting` under its row, or under the mode.
    fn give(&mut self, waiting: Vec<Waiting>) {
        let held = self.mode.as_ref().map(|m| m.word);
        for mut w in waiting {
            w.waits.mine = held == Some("never");
            w.waits.holds = w.key.is_none() && held == Some(w.value) && !w.waits.in_file;
            match w.key {
                None => self.waits = Some(w.waits),
                Some(key) => {
                    if let Some(row) = self.rows.iter_mut().find(|r| r.key == Some(key)) {
                        row.waits = Some(w.waits);
                    }
                }
            }
        }
    }

    /// Drops what waits no more: asked at each answer, not only at each reading.
    fn keep_waiting(&mut self, state: &crate::state::State, now: DateTime<Utc>) {
        let now_says = |mut w: Waits| {
            w.is = w.says(state, now)?;
            Some(w)
        };
        self.waits = self.waits.take().and_then(now_says);
        for row in &mut self.rows {
            row.waits = row.waits.take().and_then(now_says);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Start {
    role: &'static str,
    model: String,
    /// As `[roles]` writes the role; none where the role has no class to set here.
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<&'static str>,
    /// The repository's own file sets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<RepoSet>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct RepoSet {
    file: &'static str,
    /// The file on the default branch, on GitHub; none for another forge or none.
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<String>,
}

/// Where `slug`'s own file is read on its forge.
fn repo_file(slug: &str, checkout: &Path) -> RepoSet {
    let file = save::FILE;
    let link = crate::forge::require_github(slug).ok().and_then(|()| {
        let head = crate::worktree::git(checkout, &["rev-parse", "--abbrev-ref", "origin/HEAD"])?;
        let branch = head.trim().strip_prefix("origin/")?.to_string();
        Some(format!("https://github.com/{slug}/blob/{branch}/{file}"))
    });
    RepoSet { file, link }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Choice {
    class: &'static str,
    model: String,
}

/// The roles whose class a person sets here.
const SET_HERE: [(Role, &str); 3] = [
    (Role::ProjectLead, "project-lead"),
    (Role::GoalLead, "goal-lead"),
    (Role::Reader, "reader"),
];

/// What the window calls a role.
fn labelled(role: Role) -> &'static str {
    match role {
        Role::ProjectLead => "Project lead",
        Role::GoalLead => "Goal lead",
        Role::Reader => "Reviewer",
        Role::Implementer => "Implementer",
        Role::Coordinator => "Coordinator",
        Role::Analysis => "Analysis",
    }
}
const CLASSES: [(Class, &str); 3] = [
    (Class::Strong, "strong"),
    (Class::Medium, "medium"),
    (Class::Cheap, "cheap"),
];

/// What the profiles start, in words: a model's short word as a name, an id as it is, a
/// profile with none by its own name.
fn named(cfg: &FleetConfig, profiles: &[String]) -> Option<String> {
    // `--model=` with nothing after it names no model.
    let model =
        |p: &String| crate::starts::model_of(&cfg.profiles[p].args).filter(|m| !m.is_empty());
    let name = |profile: &String| match model(profile) {
        Some(m) if m.chars().all(|c| c.is_ascii_lowercase()) => {
            m[..1].to_ascii_uppercase() + &m[1..]
        }
        Some(m) => m,
        None => profile.clone(),
    };
    let mut names = Vec::new();
    for n in profiles.iter().map(name) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    (!names.is_empty()).then(|| names.join(", "))
}

/// The roles of the drawn list, as a spawn in `checkout` reads them, and what they can be set
/// to; a file it cannot read shows none. An implementer's class is the lead's estimate, so no
/// model is named for it.
fn models(machine: &Path, slug: &str, checkout: &Path) -> (Vec<Start>, Vec<Choice>) {
    let Ok((cfg, _)) = crate::fleet_config::load_in(checkout, Some(machine)) else {
        return Default::default();
    };
    let all = cfg.models();
    let of = |role: Role| named(&cfg, &all.iter().find(|m| m.role == role)?.profiles);
    let lead_picks = (!cfg.classes.is_empty()).then(|| "The lead picks".to_string());
    let key = |role: Role| (SET_HERE.iter().find(|(r, _)| *r == role)).map(|(_, k)| *k);
    let rows = [
        (Role::ProjectLead, of(Role::ProjectLead)),
        (Role::GoalLead, of(Role::GoalLead)),
        (Role::Implementer, lead_picks),
        (Role::Reader, of(Role::Reader)),
    ];
    let rows = (rows.into_iter())
        .filter_map(|(role, model)| {
            let theirs = key(role).is_some() && cfg.repo_roles.contains(&role);
            Some(Start {
                role: labelled(role),
                model: model?,
                key: key(role).filter(|_| !theirs),
                repo: theirs.then(|| repo_file(slug, checkout)),
            })
        })
        .collect();
    let mut choices: Vec<Choice> = Vec::new();
    for (class, word) in CLASSES {
        if let Some(model) = named(&cfg, &cfg.of_class(class))
            && !choices.iter().any(|c| c.model == model)
        {
            choices.push(Choice { class: word, model });
        }
    }
    (rows, choices)
}

/// `src` with each role of `set` given its class in `[roles]`, every other line kept. The
/// result is read again and must say exactly that, or nothing is changed.
fn with_roles(src: &str, set: &BTreeMap<String, String>) -> Result<String> {
    let by_hand = "cannot set [roles] in place; write it by hand";
    let mut want: toml::Table = src.parse()?;
    let mut roles = match want.remove("roles") {
        None => toml::Table::new(),
        Some(toml::Value::Table(t)) => t,
        Some(_) => bail!(by_hand),
    };
    let mut lines: Vec<String> = src.lines().map(String::from).collect();
    let header =
        |lines: &[String]| (lines.iter()).position(|l| crate::setup::is_header(l, Some("roles")));
    if header(&lines).is_none() {
        lines.extend([String::new(), "[roles]".to_string()]);
    }
    let h = header(&lines).context(by_hand)?;
    for (role, class) in set {
        roles.insert(role.clone(), class.clone().into());
        let entry = format!("{role} = {}", toml::Value::String(class.clone()));
        let end = (h + 1..lines.len())
            .find(|&i| crate::setup::is_header(&lines[i], None))
            .unwrap_or(lines.len());
        let old = (h + 1..end).find(|&i| crate::setup::key_of(&lines[i]).as_deref() == Some(role));
        match old {
            Some(i) => lines[i] = entry,
            None => lines.insert(h + 1, entry),
        }
    }
    want.insert("roles".into(), roles.into());
    let out = lines.join("\n") + "\n";
    if out.parse::<toml::Table>().ok().as_ref() != Some(&want) {
        bail!(by_hand);
    }
    Ok(out)
}

/// Refuses where the machine's file as `text` would not give each role of `set` its class in
/// `checkout`: what is more specific wins there, and the press would change nothing.
fn takes_effect(checkout: &Path, text: &str, set: &[(Role, Class)]) -> Result<()> {
    // Read as the machine's file it would be, from a folder of its own.
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("fleet.toml"), text)?;
    let (cfg, _) = crate::fleet_config::load_in(checkout, Some(dir.path()))?;
    let all = cfg.models();
    for &(role, class) in set {
        let named = labelled(role);
        match all.iter().find(|m| m.role == role) {
            Some(m) if m.class == class => {}
            Some(m) if m.set_in == SetIn::Repository => {
                bail!("the repository's own file sets {named}. Change it there")
            }
            _ => bail!("the repository's own file keeps your {named} from counting there"),
        }
    }
    Ok(())
}

/// Whether the machine's fleet.toml reads, and why not: the place and the kind, never a line
/// of the file, which may hold a secret.
fn readable(machine: &Path) -> Result<()> {
    let src = match std::fs::read_to_string(machine.join("fleet.toml")) {
        Ok(src) => src,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => bail!("fleet.toml cannot be read: {}", e.kind()),
    };
    let Err(e) = src.parse::<toml::Table>() else {
        return Ok(());
    };
    let at = e.span().map(|span| {
        let before = &src.as_bytes()[..span.start.min(src.len())];
        let line = before.iter().filter(|&&b| b == b'\n').count() + 1;
        let column = before.iter().rev().take_while(|&&b| b != b'\n').count() + 1;
        format!(" at line {line}, column {column}")
    });
    let kind = e.message().lines().collect::<Vec<_>>().join(", ");
    bail!(
        "fleet.toml cannot be read: {kind}{}",
        at.unwrap_or_default()
    )
}

/// "Save" of the models window: each role of `set` gets its class in the machine's file.
fn set_models(
    machine: &Path,
    project: &str,
    set: &BTreeMap<String, String>,
    on: bool,
) -> Result<()> {
    if !on {
        bail!("this release does not write that yet");
    }
    let (_, checkout) = connected(machine, project)
        .ok_or_else(|| anyhow!("no repository of {project} is connected on the hub"))?;
    readable(machine)?;
    // What else does not load is not quoted here: its words may be the file's. It is the
    // person's file only where the repository has none, or its own loads by itself.
    let (cfg, _) = crate::fleet_config::load_in(&checkout, Some(machine)).map_err(|_| {
        let theirs = checkout.join(".agent-fleet/fleet.toml").exists();
        match !theirs || crate::fleet_config::load_in(&checkout, None).is_ok() {
            true => anyhow!("your settings file has a mistake"),
            false => anyhow!("fleet.toml does not load: `agent-fleet doctor` says why"),
        }
    })?;
    let mut saved = Vec::new();
    for (key, class) in set {
        let (role, _) = (SET_HERE.iter().find(|(_, k)| k == key))
            .with_context(|| format!("{key} has no model to set here"))?;
        let (class, _) = (CLASSES.iter().find(|(_, c)| c == class))
            .with_context(|| format!("{class} is no class"))?;
        if cfg.of_class(*class).is_empty() {
            bail!("your settings name no model of that class");
        }
        saved.push((*role, *class));
    }
    let src = std::fs::read_to_string(machine.join("fleet.toml"))?;
    takes_effect(&checkout, &with_roles(&src, set)?, &saved)?;
    crate::setup::edit_machine(machine, |src| with_roles(src, set))
        .context("the machine's settings were not changed")
}

#[derive(Deserialize)]
pub(crate) struct Models {
    project: String,
    /// The class of each role to change, by the role's name in `[roles]`.
    roles: BTreeMap<String, String>,
}

/// `POST /board/goals/rules/models`: the person's "Save" on the models.
pub(crate) async fn post_models(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<Models>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let machine = hub.lock().unwrap().machine_dir.clone();
    let done = tokio::task::spawn_blocking(move || {
        let dir = machine.context("the hub has no settings folder")?;
        set_models(&dir, &b.project, &b.roles, crate::writers::WRITERS_ON)
    })
    .await;
    match done {
        Ok(Ok(())) => {
            hub.lock().unwrap().rules_read.forget_all();
            Json(serde_json::json!({})).into_response()
        }
        Ok(Err(e)) => error(StatusCode::CONFLICT, &format!("{e:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// What a reading came to: the rules, or the refusal the page is answered with.
type Reading = Result<Rules, (StatusCode, String)>;

/// Readings of the last [`KEPT`], by project. A refusal too: a project that cannot be read
/// would else run git at every ask of every open tab.
#[derive(Default)]
pub(crate) struct Readings {
    by_project: std::collections::HashMap<String, (Instant, Reading)>,
    /// Writes so far: a reading begun before one is not kept.
    written: u64,
    unopened: save::Unopened,
    /// Which projects have a screen, as of the machine's fleet.toml they were read from.
    screens: std::cell::RefCell<Option<(Stamp, std::collections::BTreeSet<String>)>>,
}

/// The file's time and size.
type Stamp = Option<(std::time::SystemTime, u64)>;

impl Readings {
    /// [`connected_projects`], read again only when the file has changed: the board asks every
    /// few seconds, under the hub's lock.
    pub(super) fn connected(&self, machine: &Path) -> std::collections::BTreeSet<String> {
        let stamp = crate::fleet_config::machine_stamp(machine);
        let mut kept = self.screens.borrow_mut();
        match &*kept {
            Some((read, projects)) if *read == stamp => projects.clone(),
            _ => {
                let projects = connected_projects(machine);
                *kept = Some((stamp, projects.clone()));
                projects
            }
        }
    }

    /// A write: `project` is read again.
    fn forget(&mut self, project: &str) {
        self.by_project.remove(project);
        self.written += 1;
    }

    /// A write every project reads.
    fn forget_all(&mut self) {
        self.by_project.clear();
        self.written += 1;
    }
}

fn word(m: MergeMode) -> &'static str {
    match m {
        MergeMode::Ask => "ask",
        MergeMode::Visible => "visible",
        MergeMode::Leads => "leads",
        MergeMode::Never => "never",
    }
}

/// The one connected repository of `project` and its checkout. Two of that name: none, as the
/// board cannot say which is meant.
pub(super) fn connected(machine: &Path, project: &str) -> Option<(String, PathBuf)> {
    let all = crate::fleet_config::registered(machine).ok()?;
    let mut named = (all.into_iter())
        .filter(|(slug, _)| crate::state::task_project(slug).eq_ignore_ascii_case(project));
    let one = named.next()?;
    named.next().is_none().then_some(one)
}

/// The projects, in lower case, whose Rules screen answers: what [`connected`] finds, read once
/// for a whole answer of the board.
pub(super) fn connected_projects(machine: &Path) -> std::collections::BTreeSet<String> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for (slug, _) in crate::fleet_config::registered(machine).unwrap_or_default() {
        let project = crate::state::task_project(&slug).to_lowercase();
        *counts.entry(project).or_default() += 1;
    }
    let ones = counts.into_iter().filter(|(_, n)| *n == 1);
    ones.map(|(project, _)| project).collect()
}

/// The log's questions and answers: the state drops an old answer, the log keeps it. Read off
/// the hub's lock.
fn asks_in_log(hub: &Shared) -> Result<Vec<Event>> {
    let db = hub.lock().unwrap().db.clone();
    let read = |s: &Store| s.of_types(&["ask.raised", "ask.answered"], 0, "", usize::MAX);
    let events = match db {
        Some(db) => read(&Store::open_readonly(&db)?)?,
        None => read(&hub.lock().unwrap().store)?,
    };
    Ok(events.into_iter().map(|(_, e)| e).collect())
}

/// Whether the newest press for `slug` is Save's yes to `mode`. A log that cannot be read
/// says no: nothing is asked.
fn saved_yes(hub: &Shared, slug: &str, mode: &str) -> bool {
    asks_in_log(hub).is_ok_and(|asks| save::last_is_yes(&asks, slug, mode))
}

/// The rows of who decides what for `slug`, as its agents on this computer are told them.
fn who_rows(
    machine: &Path,
    checkout: &Path,
    on: bool,
    lead_yes: &dyn Fn(&crate::decide::Row) -> bool,
) -> Vec<Line> {
    let said = crate::decide::said(Some(machine), Some(checkout), on);
    (crate::decide::answers(&said, lead_yes).rows())
        .map(|(row, who, source)| {
            // The file hands it over, and only the person's yes is missing.
            let waits_for_yes = who == Who::Person
                && row.who == Who::Person
                && !said.machine_keeps(row)
                && said.repo_gives(row);
            Line {
                decision: row.decision,
                key: row.key,
                who: who.words(),
                source: match waits_for_yes {
                    true => "Repository, waits for your yes",
                    false => source.words(),
                },
                elsewhere: said.machine_keeps(row).then(|| row.who.words()),
                no_pull: (row.who == Who::Person || said.machine_keeps(row))
                    && said.repo_gives(row),
                waits: None,
            }
        })
        .collect()
}

/// What `slug`, checked out at `checkout`, merges by, as [`crate::merge::rules::modes`] reads it.
/// `yes`: [`saved_yes`] of this repository, asked only where the answer matters.
fn read(
    machine: &Path,
    project: &str,
    slug: &str,
    checkout: &Path,
    yes: &dyn Fn(&str) -> bool,
    rows: Vec<Line>,
) -> Result<Rules> {
    let modes = crate::merge::rules::modes(slug, checkout, machine)?;
    if let Some(e) = modes.unread {
        return Err(e.context(format!("{slug}'s .agent-fleet/fleet.toml")));
    }
    let held = modes.held.as_deref().map(MergeMode::of);
    let mode = held.map(|held| Mode {
        word: word(held),
        from: if modes.yours.as_deref().map(MergeMode::of) == Some(held) {
            "yours"
        } else {
            "repository"
        },
    });
    let asked = (modes.theirs.as_deref().map(MergeMode::of))
        .filter(|a| held.is_some_and(|held| *a < held))
        .map(word)
        .filter(|a| !modes.own || yes(a));
    let (models, choices) = models(machine, slug, checkout);
    Ok(Rules {
        project: project.into(),
        mode,
        asked,
        waits: None,
        rows,
        models,
        choices,
        writes: crate::writers::WRITERS_ON,
        project_lead: None,
    })
}

/// `rules` with who leads the project now.
fn answered(hub: &Shared, mut rules: Rules) -> Response {
    let hub = hub.lock().unwrap();
    let now = Utc::now();
    rules.project_lead = super::project_lead(&hub.state, &rules.project, now);
    rules.keep_waiting(&hub.state, now);
    axum::Json(rules).into_response()
}

#[derive(Deserialize)]
pub(crate) struct RulesQuery {
    project: String,
}

/// `src` with `mode` in `[merge.repos."<slug>"]`, every other line kept. The result is read
/// again and must say exactly that, or nothing is changed.
fn with_mode(src: &str, slug: &str, mode: &str) -> Result<String> {
    let by_hand = "cannot set the repository's [merge.repos] mode in place; write it by hand";
    let mut want: toml::Table = src.parse()?;
    let table = |t: &mut toml::Table, key: &str| -> Result<toml::Table> {
        match t.remove(key) {
            None => Ok(toml::Table::new()),
            Some(toml::Value::Table(t)) => Ok(t),
            Some(_) => bail!(by_hand),
        }
    };
    let mut merge = table(&mut want, "merge")?;
    let mut repos = table(&mut merge, "repos")?;
    let listed = repos.keys().find(|k| k.eq_ignore_ascii_case(slug)).cloned();
    let key = listed.unwrap_or_else(|| slug.to_string());
    let mut section = table(&mut repos, &key)?;
    section.insert("mode".into(), mode.into());
    repos.insert(key.clone(), section.into());
    merge.insert("repos".into(), repos.into());
    want.insert("merge".into(), merge.into());

    let entry = format!("mode = {}", toml::Value::String(mode.into()));
    let is_ours = |line: &String| {
        let line = line.trim();
        let parsed = line
            .starts_with('[')
            .then(|| line.parse::<toml::Table>().ok());
        parsed.flatten().is_some_and(|t| {
            let repos = t.get("merge").and_then(|m| m.get("repos"));
            repos.and_then(|r| r.get(&key)).is_some()
        })
    };
    let mut lines: Vec<String> = src.lines().map(String::from).collect();
    match lines.iter().position(is_ours) {
        Some(h) => {
            let end = (h + 1..lines.len())
                .find(|&i| crate::setup::is_header(&lines[i], None))
                .unwrap_or(lines.len());
            let old =
                (h + 1..end).find(|&i| crate::setup::key_of(&lines[i]).as_deref() == Some("mode"));
            match old {
                Some(i) => lines[i] = entry,
                None => lines.insert(h + 1, entry),
            }
        }
        None => {
            let name = toml::Value::String(key.clone());
            lines.extend([String::new(), format!("[merge.repos.{name}]"), entry]);
        }
    }
    let out = lines.join("\n") + "\n";
    if out.parse::<toml::Table>().ok().as_ref() != Some(&want) {
        bail!(by_hand);
    }
    Ok(out)
}

/// The other computers of this hub, each with the repositories it last reported: one that is
/// away still counts.
type Others = Vec<(String, Vec<String>)>;

/// Why the press would change nothing that a merge of `slug` reads: the merges run on another
/// computer than the one whose file this writes. `host` is `[merge] host` as it counts there,
/// with `here` for whether a name is the hub's own computer.
fn runs_elsewhere(
    slug: &str,
    host: Option<&str>,
    here: impl Fn(&str) -> bool,
    others: &Others,
) -> Option<String> {
    let there: Vec<&str> = match host {
        Some(h) if here(h) => Vec::new(),
        Some(h) => vec![h],
        None => (others.iter())
            .filter(|(_, repos)| repos.iter().any(|r| r.eq_ignore_ascii_case(slug)))
            .map(|(name, _)| name.as_str())
            .collect(),
    };
    (!there.is_empty()).then(|| {
        format!(
            "merges of {slug} run on {}: this setting belongs in the fleet.toml there",
            there.join(", ")
        )
    })
}

/// "Allow it" (`mode` is what the repository asks for) or "Keep mine" (`mode` is what holds).
/// `on` is [`crate::writers::WRITERS_ON`]. A press for what the screen no longer asks is refused,
/// and one already written is done. `Some(slug)`: "Keep mine" was written now, to be recorded.
fn allow(
    machine: &Path,
    project: &str,
    mode: &str,
    on: bool,
    here: impl Fn(&str) -> bool,
    others: &Others,
    yes: &dyn Fn(&str, &str) -> bool,
) -> Result<Option<String>> {
    if !on {
        bail!("this release does not write merge rules yet");
    }
    let (slug, checkout) = connected(machine, project)
        .ok_or_else(|| anyhow!("no repository of {project} is connected on the hub"))?;
    let host = crate::merge::rules::modes(&slug, &checkout, machine)?.host;
    if let Some(why) = runs_elsewhere(&slug, host.as_deref(), here, others) {
        bail!(why);
    }
    let now = read(
        machine,
        project,
        &slug,
        &checkout,
        &|m| yes(&slug, m),
        Vec::new(),
    )?;
    let offered = [now.asked, now.mode.as_ref().map(|m| m.word)];
    if now.asked.is_none() || !offered.contains(&Some(mode)) {
        let modes = crate::merge::rules::modes(&slug, &checkout, machine)?;
        if modes.own && modes.yours.as_deref() == Some(mode) {
            return Ok(None);
        }
        bail!("what {slug} asks for is not what this page showed; look again");
    }
    crate::setup::edit_machine(machine, |src| with_mode(src, &slug, mode))
        .context("the machine's settings were not changed")?;
    Ok((now.asked != Some(mode)).then_some(slug))
}

#[derive(Deserialize)]
pub(crate) struct Allowed {
    project: String,
    mode: String,
}

/// `POST /board/goals/rules`: the person's press on the yellow box.
pub(crate) async fn post_rules(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<Allowed>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let (machine, local, others) = {
        let hub = hub.lock().unwrap();
        let others: Others = (hub.state.hosts.iter())
            .filter(|(name, _)| !crate::hub::panes::is_here(&hub.local, name))
            .map(|(name, h)| (name.clone(), h.repos.clone()))
            .collect();
        (hub.machine_dir.clone(), hub.local.clone(), others)
    };
    let on = crate::writers::WRITERS_ON;
    let shared = hub.clone();
    let done = tokio::task::spawn_blocking(move || {
        let dir = machine.context("the hub has no settings folder")?;
        let here = |name: &str| crate::hub::panes::is_here(&local, name);
        let yes = |slug: &str, mode: &str| saved_yes(&shared, slug, mode);
        if let Some(slug) = allow(&dir, &b.project, &b.mode, on, here, &others, &yes)? {
            let mut hub = shared.lock().unwrap();
            save::keep(&mut hub, &b.project, &slug, &b.mode)
                .context("yours holds, but Keep mine is not recorded; press it again")?;
        }
        anyhow::Ok(b.project)
    })
    .await;
    match done {
        Ok(Ok(project)) => {
            let mut hub = hub.lock().unwrap();
            hub.rules_read.forget(&project);
            Json(serde_json::json!({})).into_response()
        }
        Ok(Err(e)) => error(StatusCode::CONFLICT, &format!("{e:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `GET /board/goals/rules?project=`: git is run off the hub's lock, and one reading serves a
/// minute.
pub(crate) async fn get_rules(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<RulesQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let shared_hub = hub.clone();
    let (machine, written) = {
        let hub = hub.lock().unwrap();
        if let Some((at, reading)) = hub.rules_read.by_project.get(&q.project)
            && at.elapsed() < KEPT
        {
            let reading = reading.clone();
            drop(hub);
            return said(&shared_hub, reading);
        }
        (hub.machine_dir.clone(), hub.rules_read.written)
    };
    let project = q.project.clone();
    let shared = hub.clone();
    let read = tokio::task::spawn_blocking(move || {
        let dir = machine?;
        let (slug, checkout) = connected(&dir, &project)?;
        // Read once for the whole answer, and only where something asks. A log that cannot be
        // read says no to each: nothing is asked.
        let once = std::cell::OnceCell::new();
        let asks =
            || -> &Vec<Event> { once.get_or_init(|| asks_in_log(&shared).unwrap_or_default()) };
        let yes = |mode: &str| save::last_is_yes(asks(), &slug, mode);
        let on = crate::writers::WRITERS_ON;
        let lead_yes = |row: &crate::decide::Row| crate::decide::saved_lead(asks(), &slug, row);
        // Before the rows are read: it may fetch.
        let log: &[Event] = if on { asks() } else { &[] };
        let ended = |pr: &str| {
            let has = has_pull(&shared.lock().unwrap().state, pr);
            matches!(has, Forge::Merged(_) | Forge::Closed(_))
        };
        let waiting = read_waiting(log, &ended, &dir, &slug, &checkout);
        let rows = who_rows(&dir, &checkout, on, &lead_yes);
        let rules = read(&dir, &project, &slug, &checkout, &yes, rows);
        Some(rules.map(|mut rules| {
            rules.give(waiting);
            rules
        }))
    })
    .await;
    let reading: Reading = match read {
        Ok(Some(Ok(rules))) => Ok(rules),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            format!("no repository of {} is connected on the hub", q.project),
        )),
        Ok(Some(Err(e))) => Err((StatusCode::CONFLICT, format!("{e:#}"))),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let mut held = hub.lock().unwrap();
    if held.rules_read.written == written {
        let kept = (Instant::now(), reading.clone());
        held.rules_read.by_project.insert(q.project, kept);
    }
    drop(held);
    said(&hub, reading)
}

fn said(hub: &Shared, reading: Reading) -> Response {
    match reading {
        Ok(rules) => answered(hub, rules),
        Err((status, why)) => error(status, &why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let mut git = std::process::Command::new("git");
        git.current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
        assert!(
            git.args(args).output().unwrap().status.success(),
            "{args:?}"
        );
    }

    /// A checkout with an origin whose default branch has `theirs`, and a working tree that says
    /// something else.
    fn read_with(yours: &str, theirs: &str) -> Rules {
        read_of(yours, Some(theirs))
    }

    /// [`read_with`]; no `theirs`: the repository has no fleet.toml at all.
    fn read_of(yours: &str, theirs: Option<&str>) -> Rules {
        read_saved(yours, theirs, &|_| false)
    }

    /// [`read_of`]; `yes`: the mode whose Save yes is the newest press.
    fn read_saved(yours: &str, theirs: Option<&str>, yes: &dyn Fn(&str) -> bool) -> Rules {
        let dir = tempfile::tempdir().unwrap();
        let (origin, checkout) = (dir.path().join("origin"), dir.path().join("co"));
        std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let file = origin.join(".agent-fleet/fleet.toml");
        match theirs {
            Some(said) => std::fs::write(file, said).unwrap(),
            None => std::fs::write(origin.join("readme"), "shop").unwrap(),
        }
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-q", "-m", "rules"]);
        git(dir.path(), &["clone", "-q", "origin", "co"]);
        let working = "[merge]\nmode = \"never\"";
        if theirs.is_some() {
            std::fs::write(checkout.join(".agent-fleet/fleet.toml"), working).unwrap();
        }
        let yours = format!("{yours}\n[repos]\n\"o/shop\" = {:?}\n", checkout);
        std::fs::write(dir.path().join("fleet.toml"), yours).unwrap();
        let (slug, co) = connected(dir.path(), "shop").unwrap();
        let rows = who_rows(dir.path(), &co, false, &|_| false);
        read(dir.path(), "shop", &slug, &co, yes, rows).unwrap()
    }

    #[test]
    fn a_rules_screen_says_which_mode_holds_and_where_it_is_set() {
        let got = read_with("[merge]\nmode = \"visible\"", "[merge]\nmode = \"leads\"");
        assert_eq!(
            got.mode.map(|m| (m.word, m.from)),
            Some(("visible", "yours"))
        );
        assert_eq!(got.asked, Some("leads"));
        let got = read_with("[merge]\nmode = \"visible\"", "[merge]\nmode = \"ask\"");
        assert_eq!(
            got.mode.map(|m| (m.word, m.from)),
            Some(("ask", "repository"))
        );
        assert_eq!(got.asked, None);
        // "Allow it" or "Keep mine" wrote the section: the box is not shown again.
        for said in ["visible", "leads"] {
            let yours =
                format!("[merge]\nmode = \"visible\"\n[merge.repos.\"o/shop\"]\nmode = \"{said}\"");
            let got = read_with(&yours, "[merge]\nmode = \"leads\"");
            assert_eq!(got.asked, None, "{said}");
            assert_eq!(got.mode.map(|m| (m.word, m.from)), Some((said, "yours")));
        }
        let got = read_with("", "");
        assert_eq!((got.mode, got.asked, got.writes), (None, None, false));
        assert_eq!(got.rows.len(), crate::decide::rows().len());
    }

    #[test]
    fn who_decides_is_the_default_branchs_word_and_only_the_persons_hands_over() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, co) = (dir.path().join("origin"), dir.path().join("co"));
        std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let theirs = "[decide]\nuser_sees = \"lead\"\ncode = \"you\"\n";
        std::fs::write(origin.join(".agent-fleet/fleet.toml"), theirs).unwrap();
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-q", "-m", "rules"]);
        git(dir.path(), &["clone", "-q", "origin", "co"]);
        // What the working tree says counts for nothing.
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "[decide]\ndeploy = \"lead\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[decide]\ndeploy = \"lead\"\n",
        )
        .unwrap();
        // A checkout registered below the root reads the root's file.
        let below = co.join("sub");
        std::fs::create_dir_all(&below).unwrap();
        let said_at = |at: &Path, on, yes: bool| {
            let rows = who_rows(dir.path(), at, on, &|_| yes);
            let of = |d: &str| rows.iter().find(|l| l.decision.starts_with(d)).unwrap();
            ["What a user", "Deploy", "Code"].map(|d| (of(d).who, of(d).source))
        };
        let said = |on, yes| said_at(&co, on, yes);
        assert_eq!(said_at(&below, true, false), said(true, false));
        let (you, lead) = ("You", "Goal lead");
        assert_eq!(
            said(true, false),
            [
                (you, "Repository, waits for your yes"),
                (lead, "Your settings"),
                (you, "Repository")
            ]
        );
        assert_eq!(said(true, true)[0], (lead, "Repository"));
        assert_eq!(
            said(false, true),
            [(you, "Default"), (you, "Default"), (lead, "Default")]
        );
    }

    #[test]
    fn the_models_save_writes_roles_and_keeps_every_other_line() {
        let profiles = "brief = \"b.md\"\n[profiles.big]\nkind = \"claude\"\nargs = [\"--model\", \"opus\"]\n\
                        [profiles.mid]\nkind = \"claude\"\nargs = [\"--model\", \"sonnet\"]\n\
                        [[rules]]\nprofile = [\"big\", \"mid\"]\n\
                        [classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\n";
        let set = |pairs: &[(&str, &str)]| {
            let pairs = pairs.iter().map(|(a, b)| (a.to_string(), b.to_string()));
            pairs.collect::<BTreeMap<_, _>>()
        };
        for before in [
            "",
            "# mine\n[roles]\nanalysis = \"cheap\" # kept\ngoal-lead = \"cheap\"\n",
        ] {
            let src = format!("{profiles}{before}");
            let new = with_roles(&src, &set(&[("goal-lead", "strong")])).unwrap();
            assert!(new.contains("goal-lead = \"strong\""), "{new}");
            for line in src.lines().filter(|l| !l.starts_with("goal-lead")) {
                assert!(new.lines().any(|n| n == line), "{line}");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("co");
        std::fs::create_dir_all(checkout.join(".agent-fleet")).unwrap();
        let file = dir.path().join("fleet.toml");
        let yours = format!("{profiles}[repos]\n\"o/shop\" = {checkout:?}\n");
        std::fs::write(&file, &yours).unwrap();
        let save = |role, class, on| set_models(dir.path(), "shop", &set(&[(role, class)]), on);
        let refused = |r: Result<()>| r.unwrap_err().to_string();
        assert!(refused(save("goal-lead", "strong", false)).contains("does not write"));
        assert!(refused(save("implementer", "strong", true)).contains("no model to set"));
        assert!(refused(save("goal-lead", "huge", true)).contains("no class"));
        assert!(refused(save("goal-lead", "cheap", true)).contains("no model of that class"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), yours);
        save("goal-lead", "strong", true).unwrap();
        // What the repository's own file sets is shown with where to read it, and not offered.
        let theirs = checkout.join(".agent-fleet/fleet.toml");
        std::fs::write(&theirs, "[roles]\ngoal-lead = \"medium\"\n").unwrap();
        let (rows, _) = models(dir.path(), "o/r", &checkout);
        let set = rows.iter().find(|r| r.role == "Goal lead").unwrap();
        assert_eq!(set.key, None);
        assert_eq!(set.repo.as_ref().unwrap().file, ".agent-fleet/fleet.toml");
        assert!(
            rows.iter()
                .all(|r| r.role == "Goal lead" || r.repo.is_none())
        );
        std::fs::remove_file(&theirs).unwrap();
        let good = std::fs::read_to_string(&file).unwrap();
        std::fs::write(
            &file,
            format!("{good}[roles]\nreader = 5\n").replacen(
                "[roles]\ngoal-lead",
                "[roles.old]\ngoal-lead",
                1,
            ),
        )
        .unwrap();
        let got = refused(save("goal-lead", "strong", true));
        assert_eq!(got, "your settings file has a mistake");
        std::fs::write(&file, good).unwrap();
        let (rows, choices) = models(dir.path(), "o/r", &checkout);
        let goal = rows.iter().find(|r| r.key == Some("goal-lead")).unwrap();
        assert_eq!(goal.model, "Opus");
        let offered: Vec<_> = choices
            .iter()
            .map(|c| (c.class, c.model.as_str()))
            .collect();
        assert_eq!(offered, [("strong", "Opus"), ("medium", "Sonnet")]);
        // What the repository's own file sets, this computer's does not change.
        let theirs = "[roles]\nproject-lead = \"medium\"\n";
        std::fs::write(checkout.join(".agent-fleet/fleet.toml"), theirs).unwrap();
        let got = refused(save("project-lead", "strong", true));
        assert!(
            got.contains("repository's own file sets Project lead. Change it there"),
            "{got}"
        );
        // A repository's looser reader is not taken until the machine's is as loose, so the
        // saved class would lose to it.
        let theirs = "[roles]\nreader = \"medium\"\n";
        std::fs::write(checkout.join(".agent-fleet/fleet.toml"), theirs).unwrap();
        let cheap = format!("{yours}[profiles.small]\nkind = \"claude\"\n")
            .replace("[classes]\n", "[classes]\ncheap = [\"small\"]\n");
        std::fs::write(&file, &cheap).unwrap();
        let got = refused(save("reader", "cheap", true));
        assert!(
            got.contains("repository's own file sets Reviewer. Change it there"),
            "{got}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), cheap);
        save("reader", "medium", true).unwrap();
    }

    #[test]
    fn a_rules_screen_names_a_model_by_role_only_with_classes() {
        let profiles = "brief = \"b.md\"\n[profiles.big]\nkind = \"claude\"\nargs = [\"--model\", \"opus\"]\n\
                        [profiles.mid]\nkind = \"codex\"\n[[rules]]\nprofile = [\"big\", \"mid\"]\n";
        assert!(read_with(profiles, "").models.is_empty());
        let got = read_with(
            &format!("{profiles}[classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\n"),
            "",
        );
        // A repository with no file of its own reads the machine's `[classes]` too.
        let bare = read_of(
            &format!("{profiles}[classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\n"),
            None,
        );
        assert_eq!(bare.models, got.models);
        let said: Vec<_> = got
            .models
            .iter()
            .map(|m| (m.role, m.model.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                ("Project lead", "Opus"),
                ("Goal lead", "mid"),
                ("Implementer", "The lead picks"),
                ("Reviewer", "Opus"),
            ]
        );
    }

    #[test]
    fn an_empty_model_argument_shows_the_profiles_name() {
        let toml = "brief = \"b.md\"\n[profiles.blank]\nkind = \"claude\"\nargs = [\"--model=\"]\n\
                    [[rules]]\nprofile = \"blank\"\n[classes]\nstrong = [\"blank\"]\n";
        let got = read_with(toml, "");
        assert_eq!(got.models[0].model, "blank", "{:?}", got.models.len());
    }

    #[test]
    fn allow_it_writes_the_one_key_of_the_machines_section_and_keeps_every_line() {
        let src = "# mine\n[merge]\nmode = \"visible\" # fleet\n";
        let added = with_mode(src, "o/shop", "leads").unwrap();
        assert_eq!(
            added,
            format!("{src}\n[merge.repos.\"o/shop\"]\nmode = \"leads\"\n")
        );
        let held = "[merge.repos.'O/Shop'] # ours\ngate = \"make\"\n\n[repos]\n";
        assert_eq!(
            with_mode(held, "o/shop", "ask").unwrap(),
            "[merge.repos.'O/Shop'] # ours\nmode = \"ask\"\ngate = \"make\"\n\n[repos]\n"
        );
        let again = with_mode(&added, "o/shop", "ask").unwrap();
        assert_eq!(again, added.replace("\"leads\"", "\"ask\""));
        assert!(with_mode("[merge]\nrepos = { \"o/shop\" = {} }\n", "o/shop", "ask").is_err());
    }

    #[test]
    fn a_press_on_the_yellow_box_is_taken_once_and_only_while_the_switch_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, co) = (dir.path().join("origin"), dir.path().join("co"));
        std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let theirs = "[merge]\nmode = \"leads\"\n";
        std::fs::write(origin.join(".agent-fleet/fleet.toml"), theirs).unwrap();
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-q", "-m", "rules"]);
        git(dir.path(), &["clone", "-q", "origin", "co"]);
        let file = dir.path().join("fleet.toml");
        let mine = format!("[merge]\nmode = \"visible\"\n[repos]\n\"o/shop\" = {co:?}\n");
        for (mode, held) in [("leads", "leads"), ("visible", "visible")] {
            std::fs::write(&file, &mine).unwrap();
            let alone = Others::new();
            let here = |h: &str| h == "me";
            let press = |on| allow(dir.path(), "shop", mode, on, here, &alone, &|_, _| false);
            assert!(press(false).is_err(), "switch off");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
            let never = allow(dir.path(), "shop", "never", true, here, &alone, &|_, _| {
                false
            });
            assert!(never.is_err(), "not offered");
            let other = vec![("box".to_string(), vec!["O/Shop".to_string()])];
            let why =
                allow(dir.path(), "shop", mode, true, here, &other, &|_, _| false).unwrap_err();
            assert!(why.to_string().contains("run on box"), "{why}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
            press(true).unwrap();
            press(true).unwrap();
            let got = read(dir.path(), "shop", "o/shop", &co, &|_| false, Vec::new()).unwrap();
            assert_eq!((got.asked, got.mode.unwrap().word), (None, held));
        }
    }

    #[test]
    fn a_looser_file_is_asked_over_the_machines_mode_after_saves_yes_alone() {
        let yours = "[merge.repos.\"o/shop\"]\nmode = \"ask\"";
        for (yes, asked) in [("leads", Some("leads")), ("visible", None)] {
            let got = read_saved(yours, Some("[merge]\nmode = \"leads\""), &|m| m == yes);
            assert_eq!(got.asked, asked, "{yes}");
            assert_eq!(got.mode.map(|m| (m.word, m.from)), Some(("ask", "yours")));
        }
        let got = read_saved(yours, Some("[merge]\nmode = \"never\""), &|_| true);
        assert_eq!(got.asked, None, "stricter");
    }

    #[test]
    fn a_press_is_taken_only_where_the_hubs_own_computer_runs_the_merges() {
        let here = |h: &str| h == "me";
        let works = |name: &str, repo: &str| (name.to_string(), vec![repo.to_string()]);
        let others = vec![works("box", "o/shop"), works("mac", "o/other")];
        let said = |host, others: &Others| runs_elsewhere("o/shop", host, here, others);
        assert_eq!(said(Some("me"), &others), None);
        assert!(
            said(Some("big"), &Others::new())
                .unwrap()
                .contains("run on big")
        );
        assert!(said(None, &others).unwrap().contains("run on box:"));
        assert_eq!(said(None, &vec![works("mac", "o/other")]), None);
    }

    #[tokio::test]
    async fn a_project_that_cannot_be_read_is_read_once_a_minute() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fleet.toml"), "").unwrap();
        let mut hub = crate::hub::Hub::new(Store::memory().unwrap()).unwrap();
        hub.machine_dir = Some(dir.path().into());
        let hub: Shared = std::sync::Arc::new(std::sync::Mutex::new(hub));
        let ask = || async {
            let scope = Scope::Shared(Default::default());
            let project = RulesQuery {
                project: "shop".into(),
            };
            let got = get_rules(AxState(hub.clone()), Extension(scope), Query(project)).await;
            got.status()
        };
        assert_eq!(ask().await, StatusCode::NOT_FOUND);
        // It can be read now; a second ask that read would say so.
        let origin = dir.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "rules"]);
        git(dir.path(), &["clone", "-q", "origin", "co"]);
        let repos = format!("[repos]\n\"o/shop\" = {:?}\n", dir.path().join("co"));
        std::fs::write(dir.path().join("fleet.toml"), repos).unwrap();
        assert_eq!(ask().await, StatusCode::NOT_FOUND);
        // A press that writes forgets a refusal as it forgets a reading.
        hub.lock().unwrap().rules_read.forget("shop");
        assert_eq!(ask().await, StatusCode::OK);
    }
}
