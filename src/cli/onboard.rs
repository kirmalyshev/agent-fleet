//! `agent-fleet setup` (#1899). Here is `--check`: what is on this machine and in its fleet, each
//! in one line with a check mark or what fixes it. It only reads: nothing is written, installed,
//! started or signed in. The steps are in `onboard/steps.rs`.

use std::fmt::Write as _;
use std::io::IsTerminal;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;

use super::ctx::Ctx;
use super::remote_board;
use crate::client::{DEFAULT_INSTANCE, HubSays};
use crate::program::Program;
use crate::{doctor, fleet_config, kill, platform, setup, ui};

mod board;
mod chat;
mod closing;
mod downgrade;
mod elsewhere;
mod made;
mod merge_mode;
mod proof;
mod run;
mod session;
mod shift;
mod skill;
mod steps;
mod still;

pub(crate) use steps::follow_moved;
pub(in crate::cli) use steps::typed_command;
mod last_words;
mod stop;
mod units;

pub(crate) use downgrade::prepare_downgrade;
pub(crate) use merge_mode::an_agents;
pub(crate) use merge_mode::of_added as merges_of_added;
pub(crate) use run::Agreed;

/// Whether the person told `setup` yes to the coordinator's chat, and no no (#2227).
pub(crate) fn chat_agreed(data_dir: &Path) -> Result<bool> {
    Ok(run::said_yes(data_dir, Agreed::CoordinatorInT3Code)?
        && !run::said_yes(data_dir, Agreed::CoordinatorInHerdr)?)
}
pub(crate) use steps::{Answers, strongest_model};

/// What `setup --guide` prints: built in, so it is as old as the program that prints it.
pub(crate) const GUIDE: &str = include_str!("../../docs/SETUP-GUIDE.md");

/// `agent-fleet setup --guide`.
pub(crate) fn guide() {
    // A reader that stops early, such as `head`, is no error.
    let _ = std::io::Write::write_all(&mut std::io::stdout().lock(), GUIDE.as_bytes());
}

/// How long a program may take to say whether it is signed in, and a hub to answer.
const ASK_LIMIT: Duration = Duration::from_secs(10);

/// `limit`, a time that something which goes well may take; at least as long as a test sets, so
/// that a slow machine makes no test red.
fn patience(limit: Duration) -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_PATIENCE_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    limit.max(Duration::from_secs(set.unwrap_or(0)))
}
/// How many of the health check's findings are listed here.
const FINDINGS_SHOWN: usize = 5;

/// The fleet this run is about, for the commands its lines name.
static FLEET: OnceLock<String> = OnceLock::new();

fn named(text: &str) -> String {
    let instance = FLEET.get().map_or(DEFAULT_INSTANCE, String::as_str);
    remote_board::in_fleet(text, instance)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mark {
    Good,
    /// To fix: the fleet does not work, or not all of it.
    Fix,
    /// A person has to do or decide something, or something does not work, and no check fails.
    Note,
    /// Only said.
    Said,
    /// Waited for.
    Wait,
}

#[derive(Debug, PartialEq)]
struct Line {
    mark: Mark,
    text: String,
}

fn good(text: impl Into<String>) -> Line {
    Line {
        mark: Mark::Good,
        text: text.into(),
    }
}

fn fix(text: impl Into<String>) -> Line {
    Line {
        mark: Mark::Fix,
        text: text.into(),
    }
}

impl Line {
    fn render(&self, colour: bool) -> String {
        let (sign, code) = match self.mark {
            Mark::Good => ("✓", "32"),
            Mark::Fix => ("✗", "31"),
            Mark::Note => ("!", "33"),
            Mark::Said => ("·", "2"),
            Mark::Wait => ("…", "2"),
        };
        let text = named(&self.text);
        match colour {
            true => format!("  \x1b[{code}m{sign}\x1b[0m {text}\n"),
            false => format!("  {sign} {text}\n"),
        }
    }
}

fn note(text: impl Into<String>) -> Line {
    Line {
        mark: Mark::Note,
        text: text.into(),
    }
}

fn fyi(text: impl Into<String>) -> Line {
    Line {
        mark: Mark::Said,
        text: text.into(),
    }
}

fn pending(text: impl Into<String>) -> Line {
    Line {
        mark: Mark::Wait,
        text: text.into(),
    }
}

struct Report(Vec<(&'static str, Vec<Line>)>);

impl Report {
    fn to_fix(&self) -> usize {
        let lines = self.0.iter().flat_map(|(_, lines)| lines);
        lines.filter(|l| l.mark == Mark::Fix).count()
    }

    fn render(&self, colour: bool) -> String {
        let mut out = String::new();
        for (title, lines) in &self.0 {
            let _ = writeln!(out, "{title}");
            lines.iter().for_each(|l| out.push_str(&l.render(colour)));
            out.push('\n');
        }
        let _ = match self.to_fix() {
            0 => writeln!(out, "Nothing to fix."),
            1 => writeln!(out, "1 thing to fix."),
            n => writeln!(out, "{n} things to fix."),
        };
        out
    }
}

/// What `--check` and a finished `setup` say of a repository's own scripts.
fn scripts_line(slug: &str, word: &str, has_dev_clean: bool) -> Line {
    let check = format!("(`agent-fleet repo check {slug}`)");
    match word {
        crate::repo_scripts::BROKEN => note(format!("{slug}: {word} {check}")),
        crate::repo_scripts::NO_CLEANUP => {
            let why = match has_dev_clean {
                true => "the fleet does not use `./dev clean`, which seems to be there",
                false => "the fleet knows of no command that cleans it up",
            };
            fyi(format!(
                "{slug}: when an agent is closed, only its folder is deleted. If your project \
                 makes more (a database, containers), it stays: {why} {check}"
            ))
        }
        _ => fyi(format!("{slug}: {word} {check}")),
    }
}

/// An agent program on `PATH` and whether it is signed in; `None`: not known.
struct Found {
    kind: &'static str,
    signed_in: Option<bool>,
}

fn programs(needed: &[&str], missing: &[setup::Missing], agents: &[Found]) -> Vec<Line> {
    let mut out: Vec<Line> = needed
        .iter()
        .map(|name| match missing.iter().find(|(p, _)| p == name) {
            Some((_, line)) => fix(line.clone()),
            None if *name == "gh" => good("gh, signed in"),
            None => good(*name),
        })
        .collect();
    if agents.is_empty() {
        out.push(fix(format!(
            "no agent program is installed: install one of {}",
            crate::program::offered().join(", ")
        )));
    }
    // One signed out is to fix only when no other one may do the work.
    let usable = agents.iter().any(|a| a.signed_in != Some(false));
    let mut unchecked = Vec::new();
    for a in agents {
        let login = Program::of(a.kind).and_then(|p| p.sign_in.as_ref());
        match a.signed_in {
            Some(true) => out.push(good(format!("{}, signed in", a.kind))),
            None => unchecked.push(a.kind),
            Some(false) => {
                let text = format!(
                    "{} is not signed in: run `{}`",
                    a.kind,
                    login.map_or(a.kind, |s| s.login)
                );
                out.push(if usable { note(text) } else { fix(text) });
            }
        }
    }
    if !unchecked.is_empty() {
        let also = if unchecked.len() < agents.len() {
            "also installed"
        } else {
            "installed"
        };
        out.push(fyi(format!(
            "{also}, sign-in not checked: {}",
            unchecked.join(", ")
        )));
    }
    out
}

/// What the hub's address gave.
#[derive(Debug, PartialEq)]
enum Hub {
    /// It answers to this token.
    Up,
    /// Nothing answers there.
    Down,
    /// Something answers that is not this instance's hub.
    Foreign,
    /// The hub answers with an error, or a state this binary cannot read.
    Error(String),
}

/// What a check learned of the fleet on this machine.
struct Fleet {
    url: String,
    hub: Hub,
    /// The hub's database is in this data dir: the hub ran on this machine.
    hub_is_ours: bool,
    /// The command that starts an installed service of each.
    hub_service: Option<String>,
    host_service: Option<String>,
    host: String,
    /// How long ago this machine's host reported; `None`: never.
    reported: Option<chrono::Duration>,
    /// The last report is of a host that `setup --remove` has ended since.
    host_ended: bool,
    /// The repositories of this machine's fleet.toml, with their checkout.
    repos: Vec<(String, PathBuf)>,
    /// The ones the host says it serves.
    served: Vec<String>,
    coordinator: Option<String>,
    seat: Sits,
    /// T3 Code takes connections: asked only for a coordinator in a chat.
    app_open: bool,
    findings: Vec<doctor::Finding>,
}

/// Where the seat file says the coordinator is.
#[derive(Clone, Copy, PartialEq)]
enum Sits {
    Panes,
    Chat,
    Moving,
    Unreadable,
}

impl Sits {
    fn of(data_dir: &Path) -> Sits {
        use crate::seat::{At, Read, Seat};
        match crate::seat::read(data_dir) {
            Read::Missing | Read::Seat(Seat { at: At::Home, .. }) => Sits::Panes,
            Read::Seat(Seat {
                at: At::Seated { .. },
                ..
            }) => Sits::Chat,
            Read::Seat(_) => Sits::Moving,
            Read::Unreadable(_) => Sits::Unreadable,
        }
    }
}

fn fleet(f: &Fleet) -> Vec<Line> {
    let mut out = Vec::new();
    let url = &f.url;
    out.push(match (&f.hub, &f.hub_service) {
        (Hub::Up, _) => good(format!("the hub answers at {url}")),
        (Hub::Error(why), _) => fix(format!("the hub at {url} answers with an error: {why}")),
        (Hub::Foreign, _) => fix(format!(
            "something else answers at {url}, not this instance's hub: run \
             `agent-fleet setup --port <another port>`"
        )),
        (Hub::Down, Some(start)) => fix(format!(
            "the hub is installed as a service and does not answer at {url}: run `{start}`"
        )),
        (Hub::Down, None) if !f.hub_is_ours && !local(url) => fix(format!(
            "the hub at {url} does not answer: it runs on another machine, start it there or \
             open the way to it"
        )),
        (Hub::Down, None) => fix(format!("no hub answers at {url}: run `agent-fleet setup`")),
    });
    let up = f.hub == Hub::Up;
    let host = &f.host;
    let recent = f
        .reported
        .is_some_and(|ago| ago < crate::state::HOST_DOWN_AFTER);
    let run_host = match &f.host_service {
        Some(start) => format!("run `{start}`"),
        None => "run `agent-fleet setup`".into(),
    };
    out.push(match (up, f.reported) {
        (false, _) => fyi("the host: not known while the hub does not answer"),
        (true, Some(_)) if f.host_ended => fix(format!(
            "`setup --remove` ended this machine's host ({host}): {run_host}"
        )),
        (true, Some(_)) if recent => good(format!("this machine's host ({host}) reports")),
        (true, Some(ago)) => fix(format!(
            "this machine's host ({host}) has not reported for {} min: {run_host}",
            ago.num_minutes()
        )),
        (true, None) => fix(format!("this machine ({host}) has no host: {run_host}")),
    });
    if f.repos.is_empty() {
        out.push(fix(
            "no repository is connected: run `agent-fleet setup` in its checkout",
        ));
    }
    for (slug, dir) in &f.repos {
        out.push(if !dir.is_dir() {
            fix(format!(
                "{slug}: its checkout {} is gone: run `agent-fleet repo add {slug} <checkout>`",
                dir.display()
            ))
        } else if up && recent && !f.served.contains(slug) {
            pending(format!(
                "{slug} is connected, and the host does not report it yet"
            ))
        } else {
            good(format!("{slug} is connected ({})", dir.display()))
        });
    }
    out.push(match (up, &f.coordinator) {
        _ if f.seat == Sits::Unreadable => {
            fix("the coordinator's seat file cannot be read: see `agent-fleet doctor`")
        }
        _ if f.seat == Sits::Moving => pending("the coordinator is being moved"),
        _ if f.seat == Sits::Chat && !f.app_open => fix(crate::seat::in_chat(false)),
        (false, _) => fyi("the coordinator: not known while the hub does not answer"),
        (true, Some(id)) if f.seat == Sits::Chat => {
            good(format!("the coordinator sits in a chat in T3 Code ({id})"))
        }
        (true, None) if f.seat == Sits::Chat => fix(
            "the coordinator sits in a chat in T3 Code and is not listed: a move is listed within \
             30 s, so run this again; if it stays, see `agent-fleet doctor`",
        ),
        (true, Some(id)) => good(format!("the coordinator is up ({id})")),
        (true, None) => fix("no coordinator is up: run `agent-fleet setup`"),
    });
    out
}

fn health(findings: &[doctor::Finding]) -> Vec<Line> {
    if findings.is_empty() {
        return vec![good("the health check finds nothing")];
    }
    let all = ui::doctor(findings, &[]);
    // Its `== <group> (n)` titles say nothing here.
    let mut lines = all.lines().filter(|l| !l.starts_with("=="));
    let mut out: Vec<Line> = lines
        .by_ref()
        .take(FINDINGS_SHOWN)
        .map(|l| note(l.trim()))
        .collect();
    out.push(fyi(match lines.count() {
        0 => "`agent-fleet doctor` says more".into(),
        n => format!("and {n} lines more: run `agent-fleet doctor`"),
    }));
    out
}

/// Whether `url` names this machine.
fn local(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|u| {
        u.host_str().is_some_and(|h| {
            let ip = h.trim_start_matches('[').trim_end_matches(']');
            h == "localhost"
                || ip
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|a| a.is_loopback())
        })
    })
}

/// Whether anything takes a connection at `url`: all that can be asked with no token.
fn listens(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addrs = (host, port).to_socket_addrs().ok();
    addrs
        .into_iter()
        .flatten()
        .any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok())
}

/// What `doctor` says of since when this machine has a fleet, and what is wrong with it (#2968).
pub(crate) fn since_here(
    ctx: &Ctx,
    now: chrono::DateTime<Utc>,
) -> (String, Option<doctor::Finding>) {
    let file = crate::since::file(&ctx.paths.dir);
    let line = crate::since::read(&file);
    let by_hand = still::by_hand(&ctx.cli.instance, &ctx.paths.dir).unwrap_or_default();
    let subject = file.display().to_string();
    let wrong = line.wrong(now);
    let finding = wrong.map(|detail| doctor::finding("since", subject, detail));
    (format!("{}{by_hand}", line.said()), finding)
}

fn signed_in(path: &std::ffi::OsStr, kind: &str) -> Option<bool> {
    let program = Program::of(kind)?;
    let ask = program.sign_in.as_ref()?;
    let mut c = std::process::Command::new(setup::on(path, program.process)?);
    c.args(ask.status).stdin(std::process::Stdio::null());
    let out = kill::limited_sync(c, ASK_LIMIT).ok()?;
    (ask.says)(&String::from_utf8_lossy(&out.stdout))
}

fn service(role: &str, instance: &str) -> Option<String> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let role = crate::service_unit::role_name(instance, role);
    platform::service_files(&home, config, &role)
        .into_iter()
        .find_map(|(file, start)| file.is_file().then_some(start))
}

fn settings(dir: &Path) -> Vec<Line> {
    let gone: Vec<&str> = ["fleet.toml", "brief.md", "coordinator.md"]
        .into_iter()
        .filter(|f| !dir.join(f).is_file())
        .collect();
    if !gone.is_empty() {
        return vec![fix(format!(
            "no {} in {}: run `agent-fleet setup`",
            gone.join(", "),
            dir.display()
        ))];
    }
    let read = fleet_config::mux_kind(dir).and_then(|_| fleet_config::registered(dir).map(drop));
    vec![match read {
        // A fleet set up by an older program has no rules.md, and a start then takes no rules
        // of the person's: it is named where it is, and is no fault where it is not.
        Ok(()) => good(format!(
            "{} in {}",
            match dir.join(crate::roles::RULES).is_file() {
                true => "fleet.toml, brief.md, coordinator.md and rules.md",
                false => "fleet.toml, brief.md and coordinator.md",
            },
            dir.display()
        )),
        Err(e) => fix(format!(
            "{}/fleet.toml cannot be read: {e:#}",
            dir.display()
        )),
    }]
}

async fn look_at_fleet(ctx: &Ctx, dir: &Path) -> Result<Fleet> {
    let client = ctx.client().ok();
    let url = match &client {
        Some(c) => c.hub_url().await.to_string(),
        None => steps::hub_url(ctx, None),
    };
    let mut state = None;
    let hub = match client {
        Some(c) => match c.hub_says(ASK_LIMIT).await {
            HubSays::State(s) => {
                state = Some(*s);
                Hub::Up
            }
            HubSays::Down => Hub::Down,
            HubSays::Foreign => Hub::Foreign,
            HubSays::Error(why) => Hub::Error(why),
        },
        // No token here: this instance's hub never ran, so whatever listens is not it.
        None if listens(&url) => Hub::Foreign,
        None => Hub::Down,
    };
    let now = Utc::now();
    let host = ctx.host_name();
    let reported = state.as_ref().and_then(|s| s.hosts.get(&host));
    let mut coordinator = state
        .as_ref()
        .and_then(|s| s.coordinator().map(str::to_string));
    // Never "up" of one the list only still holds (#2498).
    if let Some(id) = &coordinator
        && steps::gone(ctx, dir, id).await
    {
        coordinator = None;
    }
    Ok(Fleet {
        url,
        hub,
        hub_is_ours: ctx.paths.hub_db().exists(),
        hub_service: service("hub", &ctx.cli.instance),
        host_service: service("host", &ctx.cli.instance),
        reported: reported.map(|h| now - h.ts),
        host_ended: reported.is_some_and(|h| {
            made::ended_since(&ctx.paths.dir, h.ts)
                && !fleet_config::host_runs(&ctx.paths.dir).unwrap_or(false)
        }),
        served: reported.map(|h| h.repos.clone()).unwrap_or_default(),
        host,
        repos: fleet_config::registered(dir)
            .unwrap_or_default()
            .into_iter()
            .collect(),
        seat: Sits::of(&ctx.paths.dir),
        app_open: Sits::of(&ctx.paths.dir) == Sits::Chat && crate::seat::app_open(),
        coordinator,
        findings: state
            .as_ref()
            .map(|s| doctor::findings(s, now))
            .unwrap_or_default(),
    })
}

/// What the check and the steps both start from.
fn machine(ctx: &Ctx) -> Result<(PathBuf, std::ffi::OsString, Vec<Found>)> {
    let dir = fleet_config::machine_dir(&ctx.cli.instance);
    let dir =
        dir.ok_or_else(|| anyhow::anyhow!("no user config dir; set AGENT_FLEET_CONFIG_DIR"))?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let agents = setup::kinds_on_path()
        .into_iter()
        .map(|kind| Found {
            kind,
            signed_in: signed_in(&path, kind),
        })
        .collect();
    Ok((dir, path, agents))
}

/// `agent-fleet setup --chat-skill` (#2192), on trial: the skill and its record, nothing else of
/// the fleet or the computer, so it works on a fleet `setup` did not make.
pub(crate) fn chat_skill(instance: &str, remove: bool) -> Result<()> {
    FLEET.get_or_init(|| instance.to_string());
    let data_dir = crate::client::Paths::resolve(instance)?.dir;
    let lines = match remove {
        true => skill::take_away(&data_dir)?,
        false => {
            let files = skill::places(&setup::kinds_on_path(), |v| std::env::var_os(v));
            if files.is_empty() {
                anyhow::bail!(
                    "no agent program here reads a skill of yours: install Claude Code or Codex"
                );
            }
            std::fs::create_dir_all(&data_dir)?;
            println!("The skill `fleet` is on trial: it may change or go away.");
            skill::give(&data_dir, &files)?
        }
    };
    for line in &lines {
        println!("{line}");
    }
    if remove {
        if lines.is_empty() {
            println!("no skill of setup's here: nothing to take away");
        }
        return Ok(());
    }
    println!(
        "Each new session of your agent reads one line about it, and while a task runs the chat \
         takes one short turn about every two hours without news."
    );
    println!(
        "In T3 Code, choose the access mode and the model of a chat before your first message: a \
         new chat may start with Full access, where it runs anything without asking. To be asked \
         first, pick Supervised; what your own settings allow still runs without asking."
    );
    println!(
        "{}",
        named("Take it away: `agent-fleet setup --chat-skill --remove`")
    );
    Ok(())
}

/// `agent-fleet setup`, and with `--remove`.
pub(crate) async fn setup_fleet(ctx: Ctx, remove: bool, answers: Answers) -> Result<()> {
    FLEET.get_or_init(|| ctx.cli.instance.clone());
    merge_mode::given(answers.merges.as_deref())?;
    if remove {
        let dir = fleet_config::machine_dir(&ctx.cli.instance);
        let dir = dir.ok_or_else(|| anyhow::anyhow!("no user config dir"))?;
        return steps::remove(ctx, &dir).await;
    }
    let (dir, path, agents) = machine(&ctx)?;
    // A file that cannot be read is the steps' first line, not a guess at herdr here.
    let mux = fleet_config::registered(&dir)
        .ok()
        .and_then(|_| fleet_config::mux_kind(&dir).ok());
    let mut missing = setup::missing(&path, mux);
    if crate::forge::no_connected_repo_on_github() {
        missing.retain(|(program, _)| *program != "gh");
    }
    steps::run(ctx, &dir, answers, agents, missing).await
}

/// `setup --check`. Ends the process with 1 while something is to fix.
pub(crate) async fn check(ctx: &Ctx) -> Result<()> {
    FLEET.get_or_init(|| ctx.cli.instance.clone());
    let (dir, path, agents) = machine(ctx)?;
    // A fleet.toml that cannot be read is said under Settings; the default one is looked for.
    let mux = fleet_config::mux_kind(&dir).unwrap_or_default();
    let looked = look_at_fleet(ctx, &dir).await?;
    let mut needed = setup::needed(Some(mux));
    if crate::forge::no_connected_repo_on_github() {
        needed.retain(|program| *program != "gh");
    }
    let mut settled = settings(&dir);
    settled.extend(merge_mode::not_set(
        &dir,
        looked.repos.iter().map(|(repo, checkout)| (repo, checkout)),
    ));
    settled.extend(crate::shipped::stale(&dir).into_iter().map(|copy| {
        fyi(format!(
            "the agents' rules: {}",
            copy.detail(&ctx.cli.instance)
        ))
    }));
    let mut report = Report(vec![
        (
            "Programs",
            programs(&needed, &setup::missing(&path, Some(mux)), &agents),
        ),
        ("Settings", settled),
        ("Fleet", fleet(&looked)),
    ]);
    let mut stopped = units::failed(&ctx.cli.instance);
    stopped.extend(stray_server(&ctx.cli.instance).await);
    // A move between panes and services, or a removal, that a run did not finish.
    if let Some(what) = shift::unfinished(run::stands(&ctx.paths.dir)?) {
        stopped.push(fix(named(what)));
    }
    if !stopped.is_empty() {
        report.0.push(("Services", stopped));
    }
    // A missing script is a fact and nothing to fix (#1902).
    let mut scripts = Vec::new();
    for (slug, co) in looked.repos.iter().filter(|(_, co)| co.is_dir()) {
        let found = crate::repo_scripts::check_all(co, Some(&dir)).await;
        let word = crate::repo_scripts::word(&found);
        let has_dev_clean = (found.iter()).any(|(_, f)| *f == crate::repo_scripts::Found::DevClean);
        scripts.push(scripts_line(slug, word, has_dev_clean));
    }
    if !scripts.is_empty() {
        report.0.push(("Repositories", scripts));
    }
    if looked.hub == Hub::Up {
        report.0.push(("Health", health(&looked.findings)));
    }
    // A fact, not something `setup` can fix.
    let config = crate::fleet_config::machine_dir(&ctx.cli.instance);
    if let Some(line) = crate::limits::off_line(config.as_deref()) {
        report.0.push(("Limits", vec![fyi(line)]));
    }
    print!("{}", report.render(std::io::stdout().is_terminal()));
    if report.to_fix() > 0 {
        std::process::exit(1);
    }
    Ok(())
}

/// A tmux server that answers on the fleet's socket and is not its unit's: the unit cannot
/// start one beside it, and nothing starts it with the computer.
async fn stray_server(instance: &str) -> Option<Line> {
    // Any session name does: the server is the instance's, whatever runs in it.
    let tmux = crate::mux::Tmux::new(instance, "fleet").ok()?;
    let pid = tmux.outside_its_unit().await?;
    let unit = crate::service_unit::name(instance, "tmux");
    let server = tmux.server_name();
    Some(fix(format!(
        "a tmux server (pid {pid}) runs outside {unit}, so the service cannot have the fleet's \
         agents: when those in it have ended, run `tmux -L {server} kill-server`, then \
         `systemctl --user reset-failed {unit}` and `systemctl --user start {unit}`"
    )))
}

/// A move into or out of services replaces the host, which would carry out a move into a chat.
/// The way back to herdr does not ask: it is never blocked.
pub(crate) fn services_at_rest(data_dir: &Path) -> Result<()> {
    if !matches!(
        run::stands(data_dir)?,
        shift::At::Panes | shift::At::Services
    ) {
        anyhow::bail!(
            "a move of the hub and the host into or out of services is not finished: run \
             `agent-fleet setup` until it says it is, then this again"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_needs_a_person_has_the_exclamation_mark() {
        let shown = |l: Line| l.render(false);
        assert_eq!(shown(note("a")), "  ! a\n");
        assert_eq!(shown(fyi("b")), "  · b\n");
        assert_eq!(shown(pending("c")), "  … c\n");
        let none = |seen| shown(scripts_line("o/r", crate::repo_scripts::NO_CLEANUP, seen));
        let (seen, none) = (none(true), none(false));
        assert!(seen.contains("does not use `./dev clean`"), "{seen}");
        assert!(!seen.contains("knows of no command"), "{seen}");
        assert!(none.starts_with("  · o/r: when an agent is closed, only its folder is deleted."));
        assert!(
            none.ends_with("cleans it up (`agent-fleet repo check o/r`)\n"),
            "{none}"
        );
        assert!(
            shown(scripts_line("o/r", crate::repo_scripts::BROKEN, false)).starts_with("  ! o/r")
        );
    }

    /// #2227: the way into the chat waits for a service move to be at rest.
    #[test]
    fn a_half_done_service_move_is_not_at_rest() {
        let dir = tempfile::tempdir().unwrap();
        services_at_rest(dir.path()).unwrap();
        let attempt = run::take_over(dir.path()).unwrap();
        run::enter(dir.path(), attempt, shift::At::Written).unwrap();
        assert!(services_at_rest(dir.path()).is_err());
    }

    #[test]
    fn rules_md_is_named_where_it_is_and_no_fault_where_it_is_not() {
        let dir = tempfile::tempdir().unwrap();
        setup::init(dir.path(), &["claude"]).unwrap();
        let shown = || settings(dir.path())[0].render(false);
        let at = dir.path().display();
        assert_eq!(
            shown(),
            format!("  ✓ fleet.toml, brief.md, coordinator.md and rules.md in {at}\n")
        );
        std::fs::remove_file(dir.path().join("rules.md")).unwrap();
        assert_eq!(
            shown(),
            format!("  ✓ fleet.toml, brief.md and coordinator.md in {at}\n")
        );
    }

    fn found(kind: &'static str, signed_in: Option<bool>) -> Found {
        Found { kind, signed_in }
    }

    fn up() -> Fleet {
        Fleet {
            url: "http://127.0.0.1:7710".into(),
            hub: Hub::Up,
            hub_is_ours: true,
            hub_service: None,
            host_service: None,
            host: "h".into(),
            reported: Some(chrono::Duration::seconds(30)),
            host_ended: false,
            repos: vec![("o/r".into(), std::env::temp_dir())],
            served: vec!["o/r".into()],
            coordinator: Some("agent:h/s/coordinator".into()),
            seat: Sits::Panes,
            app_open: true,
            findings: Vec::new(),
        }
    }

    fn marks(lines: &[Line]) -> Vec<Mark> {
        lines.iter().map(|l| l.mark).collect()
    }

    #[test]
    fn a_working_fleet_has_a_check_mark_on_every_line() {
        assert_eq!(marks(&fleet(&up())), [Mark::Good; 4]);
    }

    #[test]
    fn a_hub_that_is_down_leaves_the_rest_unknown_and_names_how_to_start_it() {
        let lines = fleet(&Fleet {
            hub: Hub::Down,
            reported: None,
            coordinator: None,
            seat: Sits::Panes,
            app_open: true,
            hub_service: Some("systemctl --user start agent-fleet-hub".into()),
            ..up()
        });
        assert_eq!(
            marks(&lines),
            [Mark::Fix, Mark::Said, Mark::Good, Mark::Said]
        );
        assert!(lines[0].text.contains("systemctl --user start"));
        let far = fleet(&Fleet {
            url: "http://192.0.2.10:7710".into(),
            hub: Hub::Down,
            hub_is_ours: false,
            ..up()
        });
        assert!(far[0].text.contains("another machine"), "{}", far[0].text);
    }

    #[test]
    fn a_silent_host_and_no_coordinator_are_two_to_fix() {
        let f = Fleet {
            reported: Some(chrono::Duration::minutes(12)),
            coordinator: None,
            seat: Sits::Panes,
            app_open: true,
            ..up()
        };
        let report = Report(vec![("Fleet", fleet(&f))]);
        assert_eq!(report.to_fix(), 2);
        let said = report.render(false);
        assert!(said.contains("has not reported for 12 min"), "{said}");
        assert!(said.ends_with("2 things to fix.\n"), "{said}");
        // A report a moment old of a host that has ended since.
        let gone = fleet(&Fleet {
            reported: Some(chrono::Duration::seconds(30)),
            host_ended: true,
            ..f
        });
        assert!(
            gone.iter()
                .any(|l| l.text.contains("ended this machine's host")),
            "{}",
            gone.iter().map(|l| &*l.text).collect::<Vec<_>>().join("\n")
        );
    }

    #[test]
    fn a_program_signed_out_is_to_fix_only_when_no_other_may_work() {
        let needed = ["git", "gh"];
        let alone = programs(&needed, &[], &[found("claude", Some(false))]);
        assert_eq!(marks(&alone), [Mark::Good, Mark::Good, Mark::Fix]);
        assert!(alone[2].text.contains("claude auth login"));
        let two = [found("claude", Some(false)), found("codex", None)];
        let other = programs(&needed, &[], &two);
        assert_eq!(
            marks(&other),
            [Mark::Good, Mark::Good, Mark::Note, Mark::Said]
        );
        let many = [found("codex", None), found("agy", None)];
        let lines = programs(&needed, &[], &many);
        assert_eq!(lines[2].text, "installed, sign-in not checked: codex, agy");
        let none = programs(&needed, &[("gh", "gone".into())], &[]);
        assert_eq!(marks(&none), [Mark::Good, Mark::Fix, Mark::Fix]);
    }

    #[test]
    fn check_says_where_a_moved_coordinator_is() {
        let said = |seat, id: Option<&str>| {
            let looked = Fleet {
                url: "http://127.0.0.1:7710".into(),
                hub: Hub::Up,
                hub_is_ours: true,
                hub_service: None,
                host_service: None,
                host: "h".into(),
                reported: Some(chrono::Duration::seconds(2)),
                host_ended: false,
                repos: Vec::new(),
                served: Vec::new(),
                coordinator: id.map(str::to_string),
                seat,
                app_open: true,
                findings: Vec::new(),
            };
            format!("{:?}", fleet(&looked).last().unwrap())
        };
        assert!(said(Sits::Chat, Some("agent:h/s/coordinator")).contains("chat in T3 Code"));
        assert!(said(Sits::Chat, None).contains("is not listed"));
        assert!(!said(Sits::Chat, None).contains("agent-fleet setup"));
        assert!(said(Sits::Moving, None).contains("being moved"));
        assert!(said(Sits::Unreadable, None).contains("cannot be read"));
    }
}
