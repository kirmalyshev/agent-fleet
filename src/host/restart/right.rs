//! Putting a bare program right after a loss (#2215): the multiplexer resumed an agent's
//! session and nothing else, so it runs without the fleet's settings, arguments and variables.
//! When it rests it is left (`/exit`), its shell is set up as a spawn sets one up, and the same
//! session is started with the record's arguments. A run of the restart, so the pane is held the
//! same way; where the recovery is, is [`Stage`].

use std::collections::BTreeMap;

use super::*;
use crate::fleet_config::FleetConfig;
use crate::host::starts::{InPane, Silent};
use crate::pane_setup::{
    ProfileEnv, cargo_debuginfo_line, check_env_files, goes_first, lower, pane_identity,
    pane_ready, pane_run_confirmed, profile_env,
};
use crate::pane_shell::{program_missing, shell_alone};
use crate::right::{Move as Step, TRIES, start_args};
use crate::seat::{MayStart, may_start_coordinator};
use crate::starts::{Origin, Read, Record, Source};

/// How many recoveries may be between `/exit` and their proof at once: after a crash every
/// agent is bare together, on a machine that may just have run out of memory.
const AT_ONCE: usize = 3;

/// How long after claude's exit dialog no new `/exit` is typed.
const AFTER_DIALOG: chrono::Duration = chrono::Duration::minutes(30);

/// What its lead hears of an agent that has been due since `since`, once that is long.
fn never_rests(since: DateTime<Utc>) -> Option<String> {
    (Utc::now() - since >= NEVER_RESTS).then(|| {
        "runs without the fleet's settings and has not come to rest for 30 minutes; it is not \
         forced"
            .to_string()
    })
}

pub(super) struct Permits(Arc<tokio::sync::Semaphore>);

impl Default for Permits {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::Semaphore::new(AT_ONCE)))
    }
}

/// Where each agent's recovery is, by agent.
pub(super) const FILE: &str = "right.json";

/// How long one that does not come to rest goes on before its lead is told.
const NEVER_RESTS: chrono::Duration = chrono::Duration::minutes(30);

const AFTER: &str = "your program was started again after a loss. Your last command may have \
                     been cut off or may have run: look before you run it again.";

/// What a start needs, read again from the record and its source.
struct Start {
    kind: String,
    session: String,
    args: Vec<String>,
    cwd: String,
    settings: PathBuf,
    scratch: Option<PathBuf>,
    profile: String,
    unset_env: Vec<String>,
    env: BTreeMap<String, String>,
    env_file: BTreeMap<String, String>,
    coordinator: bool,
}

impl Start {
    fn plan(&self) -> Plan {
        Plan {
            kind: self.kind.clone(),
            session: self.session.clone(),
            herdr: true,
            mcp: None,
            settings: None,
            args: self.args.clone(),
            cwd: self.cwd.clone(),
            env: self.env.clone(),
            unset: self.unset_env.clone(),
        }
    }
}

/// How a start from a record ended.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::host) enum Outcome {
    /// The record's session runs in the pane, under the agent's name.
    Up,
    /// The program's line was not typed: why.
    NotTyped(String),
    /// It was typed, and the program is not proved up: why.
    Failed(String),
    /// The host is draining for a new binary; nothing was typed.
    Later,
}

struct PaneHold<'a> {
    host: &'a Host,
    pane: &'a str,
}

impl Drop for PaneHold<'_> {
    fn drop(&mut self) {
        let mut r = self.host.restarts.lock().unwrap();
        r.starting.remove(self.pane);
    }
}

enum Look {
    /// It runs with what it was started with.
    Fine,
    /// Not the fleet's to start now, and nothing to say.
    Leave,
    /// It is bare and is not started: why.
    Cannot(String),
    Ready(Box<Start>),
}

pub(super) fn load(dir: &Path) -> BTreeMap<String, Stage> {
    let file = dir.join(FILE);
    match std::fs::read(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        r => r
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(serde_json::from_slice(&b)?))
            .unwrap_or_else(|e| {
                eprintln!("agent-fleet host: {}: {e:#}", file.display());
                Default::default()
            }),
    }
}

fn profile_in(
    config: Option<&Path>,
    checkouts: &BTreeMap<String, PathBuf>,
    profile: &str,
    repo: &str,
) -> Result<Profile> {
    let checkout = checkouts.get(repo).ok_or_else(|| no_checkout(repo))?;
    let (cfg, dir) = crate::fleet_config::load_in(checkout, config)?;
    let cfg: FleetConfig = cfg;
    let found = cfg.profiles.get(profile).cloned();
    found.with_context(|| {
        format!(
            "profile {profile:?} is not in {}",
            dir.join("fleet.toml").display()
        )
    })
}

/// `Host::profile_checked`, for a reader that has no host.
pub(in crate::host) fn profile_checked_in(
    config: Option<&Path>,
    checkouts: &BTreeMap<String, PathBuf>,
    kind: &str,
    profile: &str,
    repo: &str,
) -> Result<Profile, String> {
    let prof = profile_in(config, checkouts, profile, repo)
        .map_err(|e| format!("its profile cannot be read: {e:#}"))?;
    if prof.kind != kind {
        return Err(format!(
            "profile {profile:?} now starts {}, not {kind}",
            prof.kind
        ));
    }
    if !prof.env_file.is_empty() {
        home()
            .context("no home directory")
            .and_then(|h| check_env_files(&prof.env_file, &h))
            .map_err(|e| format!("{e:#}"))?;
    }
    Ok(prof)
}

fn home() -> Option<PathBuf> {
    // A test never reads the operator's own files.
    if cfg!(test) {
        crate::tmpdir::base()
    } else {
        crate::tmpdir::home()
    }
}

impl Host {
    /// Moves `agent`'s recovery by its table and writes it down.
    pub(super) fn right_move(&self, agent: &str, m: &Step) -> bool {
        let mut r = self.restarts.lock().unwrap();
        self.right_moved(&mut r, agent, m)
    }

    fn right_moved(&self, r: &mut Runs, agent: &str, m: &Step) -> bool {
        let Some(next) = Stage::next(r.right.get(agent), m) else {
            return false;
        };
        match next {
            Some(s) => r.right.insert(agent.into(), s),
            None => r.right.remove(agent),
        };
        let done = serde_json::to_vec(&r.right)
            .map_err(std::io::Error::from)
            .and_then(|b| crate::files::write_private(&self.cfg.data_dir, FILE, &b));
        if let Err(e) = done {
            eprintln!("agent-fleet host: save {FILE}: {e}");
        }
        true
    }

    /// Whether this one may be put right: the program in the pane is bare, its session is the
    /// one proved the fleet's, and what it was started from can still be read.
    fn may_put_right(&self, state: &State, record: &Record, run: &InPane) -> Look {
        if record.settings_file().is_none() {
            return Look::Leave;
        }
        if !claude_setup(&run.kind) || self.own(state, &record.agent).settings_in(&run.args) {
            return Look::Fine;
        }
        if record.origin != Origin::Fleet {
            return Look::Leave;
        }
        let cannot =
            |why: String| Look::Cannot(format!("runs without the fleet's settings: {why}"));
        let Some(session) = &record.fleet_session else {
            return cannot("no session of it was ever proved the fleet's".into());
        };
        if run.session.as_ref() != Some(session) {
            return cannot(format!(
                "its pane runs a session ({}) that is not the one proved the fleet's; a \
                 person's is not touched",
                run.session.as_deref().unwrap_or("herdr names none")
            ));
        }
        if crate::scan::real(&run.cwd) != crate::scan::real(&record.folder) {
            return cannot(format!("it does not run in its folder {}", record.folder));
        }
        match self.start_of(record, session) {
            Ok(Some(start)) => Look::Ready(Box::new(start)),
            Ok(None) => Look::Leave,
            Err(why) => cannot(why),
        }
    }

    /// What a start of `session` with `record` is made from, its source read again. `Ok(None)`:
    /// it is the coordinator's and the seat is someone's in a chat.
    fn start_of(&self, record: &Record, session: &str) -> Result<Option<Start>, String> {
        // Asked before `/exit` and before a shell is set up.
        if let Some(why) = self.cfg.mux.agent_name_problem(short(&record.agent)) {
            return Err(format!(
                "{why}. Rename it: agent-fleet rename {} <new-name>",
                record.agent
            ));
        }
        let Some(settings) = record.settings_file() else {
            return Err("its record names no settings file of the fleet".into());
        };
        let fleet = record.args.clone().unwrap_or_default();
        let mut start = Start {
            kind: record.kind.clone(),
            session: session.to_string(),
            args: Vec::new(),
            cwd: record.folder.clone(),
            settings: settings.into(),
            scratch: record.scratch.clone(),
            profile: String::new(),
            unset_env: Vec::new(),
            env: pane_identity(&self.cfg.mux, &record.agent),
            env_file: BTreeMap::new(),
            coordinator: false,
        };
        let mut theirs = Vec::new();
        match &record.source {
            Source::Unknown => {
                return Err("its record says not what it was started from".into());
            }
            Source::Coordinator => match may_start_coordinator(&self.cfg.data_dir) {
                MayStart::Yes => start.coordinator = true,
                MayStart::No => return Ok(None),
                MayStart::Unreadable(why) | MayStart::Unproved(why) => return Err(why),
            },
            Source::Profile { profile, repo } => {
                let prof = self.profile_checked(&record.kind, profile, repo)?;
                theirs = prof.args;
                start.profile = profile.clone();
                start.unset_env = prof.unset_env;
                start.env.extend(prof.env);
                start.env_file = prof.env_file;
                let project = record.env.get("AGENT_FLEET_PROJECT").cloned();
                start
                    .env
                    .entry("AGENT_FLEET_PROJECT".into())
                    .or_insert_with(|| {
                        project.unwrap_or_else(|| crate::state::task_project(repo).into())
                    });
            }
        }
        let args = start_args(&theirs, &fleet, record.model.as_deref());
        let files = ["--settings", "--mcp-config", "--append-system-prompt-file"];
        // The record's own alone: a profile may give JSON or a relative path to these flags.
        if let Some(gone) = fleet
            .windows(2)
            .find(|w| files.contains(&w[0].as_str()) && !Path::new(&w[1]).is_file())
        {
            return Err(format!("{} is gone", gone[1]));
        }
        let Some(args) = crate::program::start::resume_args(&record.kind, session, &args) else {
            return Err(format!("a {} session cannot be resumed", record.kind));
        };
        start.args = args;
        Ok(Some(start))
    }

    /// Starts the session `record` proved, in the shell of `pane`: the shell set up as at a
    /// spawn, the program with what the record says, and proved there. `may_type` is asked
    /// right before the program's line is typed, each time it is; `false` types it no more. Who may be started is
    /// the caller's to say.
    pub(in crate::host) async fn start_recorded(
        &self,
        record: &Record,
        pane: &str,
        may_type: impl FnMut() -> bool + Send,
    ) -> Outcome {
        let not = |why: &str| Outcome::NotTyped(why.to_string());
        let agent = record.agent.as_str();
        if record.mux != "herdr" {
            return not(&format!("a start on {} is not built yet", record.mux));
        }
        let Some(session) = &record.fleet_session else {
            return not("no session of it was ever proved the fleet's");
        };
        let start = match self.start_of(record, session) {
            Ok(Some(start)) => start,
            Ok(None) => return not("the coordinator sits in a chat"),
            Err(why) => return Outcome::NotTyped(why),
        };
        let Some(_busy) = self.busy_guard(format!("start of {agent}")) else {
            return Outcome::Later;
        };
        if self.restart_holds(pane) || !self.restarts.lock().unwrap().starting.insert(pane.into()) {
            return not("another start or restart holds its pane");
        }
        // Lets go also when the caller drops this start half-way.
        let _hold = PaneHold { host: self, pane };
        self.start_held(agent, pane, &start, may_type).await
    }

    /// The pane's shell alone in front, and standing in `folder`: `--resume` finds a session
    /// from anywhere, so a start elsewhere would work in another tree.
    async fn shell_ready(&self, pane: &str, folder: &str) -> Result<(), String> {
        if !Path::new(folder).is_dir() {
            return Err(format!("its folder {folder} is gone"));
        }
        if shell_alone(&self.cfg.mux, pane).await != Some(true) {
            return Err("its pane has no shell alone in front".into());
        }
        let shell = self.shell_pid(pane).await;
        let at = shell
            .and_then(|p| crate::platform::cwd(u32::try_from(p).ok()?))
            .ok_or("where its pane's shell stands cannot be read")?;
        if crate::scan::real(&at) != crate::scan::real(folder) {
            return Err(format!(
                "its pane's shell stands in {at}, not in its folder {folder}"
            ));
        }
        Ok(())
    }

    async fn start_held(
        &self,
        agent: &str,
        pane: &str,
        start: &Start,
        mut may_type: impl FnMut() -> bool + Send,
    ) -> Outcome {
        // Nothing is typed into a program.
        if let Err(why) = self.shell_ready(pane, &start.cwd).await {
            return Outcome::NotTyped(why);
        }
        if let Err(e) = crate::lean::guard::admitted(None).await {
            return Outcome::NotTyped(format!("{e:#}"));
        }
        if let Err(e) = crate::lean::refresh_settings(&start.settings) {
            eprintln!("agent-fleet host: start of {agent}: settings: {e:#}");
        }
        if let Err(Stop::Fail(why) | Stop::Refuse(why)) = self.right_shell(agent, pane, start).await
        {
            return Outcome::NotTyped(why);
        }
        let mut plan = start.plan();
        match self.restart_asked(agent, &plan).await {
            Ok(more) => plan.args.extend(more),
            Err(Stop::Fail(why) | Stop::Refuse(why)) => return Outcome::NotTyped(why),
            Err(Stop::Later) => {
                return Outcome::NotTyped("the program was not asked before its start".into());
            }
        }
        // Again, right before the line: the setup takes seconds, and the multiplexer or a
        // person may have started the program meanwhile.
        if let Err(why) = self.shell_ready(pane, &start.cwd).await {
            return Outcome::NotTyped(why);
        }
        if !may_type() {
            return Outcome::NotTyped(
                "it could not be written down that it is about to be typed".into(),
            );
        }
        if let Err(why) = self.right_start(agent, pane, &plan, &mut may_type).await {
            return Outcome::Failed(why);
        }
        if let Err(Stop::Fail(why) | Stop::Refuse(why)) = self.pane_proof(agent, pane, &plan).await
        {
            return Outcome::Failed(why);
        }
        self.program_started(agent);
        self.record_restart(agent, pane).await;
        Outcome::Up
    }

    /// One look of the scan at the program of an agent with a record. `Some(Some(why))`: bare
    /// and not started; `Some(None)`: nothing to put right; `None`: not known, or in work.
    pub(in crate::host) async fn right_look(
        self: &Arc<Self>,
        state: &State,
        record: &Record,
        pane: &str,
    ) -> Result<Option<Option<String>>, Silent> {
        let agent = record.agent.as_str();
        if record.settings_file().is_none() {
            return Ok(Some(None));
        }
        let held = {
            let r = self.restarts.lock().unwrap();
            r.runs.values().any(|x| x.agent == agent || x.pane == pane)
        };
        if held {
            return Ok(None);
        }
        // A run that left no end: the host stopped under it.
        self.right_move(agent, &Step::Cut);
        let Some(run) = self.in_pane(pane).await? else {
            return Ok(None);
        };
        // Just after its server came back herdr may not have named the session yet: that one
        // is said only when a second look sees the same.
        let unnamed = run.session.is_none();
        let first = {
            let mut r = self.restarts.lock().unwrap();
            if unnamed {
                r.unnamed.insert(agent.into())
            } else {
                r.unnamed.remove(agent);
                false
            }
        };
        match self.may_put_right(state, record, &run) {
            Look::Cannot(_) if first => Ok(None),
            Look::Fine => {
                self.right_move(agent, &Step::Fine);
                Ok(Some(None))
            }
            Look::Leave => Ok(None),
            Look::Cannot(why) => {
                self.right_move(agent, &Step::Fine);
                Ok(Some(Some(why)))
            }
            Look::Ready(_) => Ok(self.right_due(agent, pane).map(Some)),
        }
    }

    /// The profile as it reads now, if a start of `kind` can be made from it.
    pub(in crate::host) fn profile_checked(
        &self,
        kind: &str,
        profile: &str,
        repo: &str,
    ) -> Result<crate::fleet_config::Profile, String> {
        let checkouts = self.cfg.checkouts_now();
        let checkouts = checkouts.map_err(|e| format!("its profile cannot be read: {e:#}"))?;
        let config = self.cfg.config_dir.as_deref();
        profile_checked_in(config, &checkouts, kind, profile, repo)
    }

    /// Starts a run for `agent`, unless it was given up. Says why its lead is to hear of it.
    fn right_due(self: &Arc<Self>, agent: &str, pane: &str) -> Option<String> {
        let id = ulid::Ulid::new().to_string();
        // A coordinator's move and its return after a crash each begin only while the other
        // does not (#2227): one lock, held over the check and the first write.
        let coordinator = agent.ends_with(&format!("/{}", crate::seat::COORDINATOR));
        let _seat = coordinator
            .then(|| crate::seat::lock(&self.cfg.data_dir))
            .transpose()
            .ok()?;
        if coordinator && may_start_coordinator(&self.cfg.data_dir) != MayStart::Yes {
            return None;
        }
        let since = {
            let mut r = self.restarts.lock().unwrap();
            self.right_moved(&mut r, agent, &Step::Seen(Utc::now()));
            let since = match r.right.get(agent) {
                Some(Stage::Due { since, .. }) => *since,
                _ => return None,
            };
            if !self.right_moved(&mut r, agent, &Step::Begin(id.clone(), Utc::now())) {
                // Held after its exit dialog: nothing runs, and its lead hears of it as of any
                // that never comes to rest.
                return never_rests(since);
            }
            let run = Run {
                agent: agent.into(),
                by: agent.into(),
                project: self.project_of(agent),
                pane: pane.into(),
                phase: Phase::Waiting,
                recover: String::new(),
                right: true,
            };
            r.runs.insert(id.clone(), run);
            r.live.insert(id.clone());
            r.save(&self.cfg.data_dir);
            since
        };
        tokio::spawn(self.clone().restart_run(id));
        never_rests(since)
    }

    fn project_of(&self, agent: &str) -> String {
        let view = self.view().ok();
        let spawn = view
            .as_ref()
            .and_then(|v| crate::state::find_spawn(&v.state, agent));
        spawn.map_or_else(
            || "default".into(),
            |s| crate::state::task_project(&s.request.repo).to_string(),
        )
    }

    /// The agents given up, with why, into what this pass tells the leads; and the entries of
    /// agents the fleet forgot go.
    pub(in crate::host) fn right_given_up(
        &self,
        state: &State,
        cannot: &mut BTreeMap<String, String>,
    ) {
        let mut r = self.restarts.lock().unwrap();
        r.right.retain(|agent, _| state.agents.remembers(agent));
        for (agent, stage) in &r.right {
            if let Stage::GivenUp { why } = stage {
                cannot.insert(agent.clone(), format!("could not be put right: {why}"));
            }
        }
    }

    /// The end of a run of this kind: its recovery moves, and a restarted agent hears of it.
    pub(super) async fn right_ended(&self, id: &str) {
        let run = self.restarts.lock().unwrap().runs.get(id).cloned();
        let Some(run) = run else { return };
        let step = match &run.phase {
            Phase::Restarted => Step::Done(id.into()),
            Phase::Refused { .. } => Step::Refused(id.into()),
            Phase::Failed { why } if run.recover.is_empty() => Step::Failed(id.into(), why.clone()),
            Phase::Failed { why } => Step::Failed(
                id.into(),
                format!("{why}. Recover it with: {}", run.recover),
            ),
            _ => return,
        };
        let done = matches!(step, Step::Done(_));
        self.right_move(&run.agent, &step);
        if done {
            let m = Known::MsgSent(MsgSent {
                to: run.agent.clone(),
                kind: "INFO".into(),
                reference: short(&run.agent).into(),
                text: AFTER.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            self.publish(self.presence(m)).await;
        }
        let mut r = self.restarts.lock().unwrap();
        r.runs.remove(id);
        r.save(&self.cfg.data_dir);
    }

    /// The proof, read now: the record, the program in the pane and what it comes from.
    async fn right_proof(&self, agent: &str, pane: &str) -> Result<Start, Stop> {
        let Read::Found(record) = crate::starts::read(&self.cfg.data_dir, agent) else {
            return refuse("its start record cannot be read");
        };
        let Ok(view) = self.view() else {
            return refuse("the fleet's state cannot be read");
        };
        let Ok(Some(run)) = self.in_pane(pane).await else {
            return refuse("what runs in its pane cannot be read");
        };
        match self.may_put_right(&view.state, &record, &run) {
            Look::Ready(start) => Ok(*start),
            Look::Cannot(why) => refuse(why),
            Look::Fine | Look::Leave => refuse("there is nothing to put right"),
        }
    }

    async fn shell_pid(&self, pane: &str) -> Option<u64> {
        let target = json!({ "pane_id": pane });
        let got = herdr_call(&self.cfg.mux, "pane.process_info", target).await;
        got.ok()?["process_info"]["shell_pid"].as_u64()
    }

    pub(super) async fn right_steps(&self, id: &str, agent: &str, pane: &str) -> Result<(), Stop> {
        let kind = self.right_proof(agent, pane).await?.kind;
        let deadline = tokio::time::Instant::now() + WAITS.idle;
        let permits = self.restarts.lock().unwrap().typed.0.clone();
        let (start, plan, shell, _busy, _permit) = loop {
            if resting(&self.restart_agent(pane).await?) {
                let plan = self.right_proof(agent, pane).await?.plan();
                let more = self.restart_asked(agent, &plan).await?;
                guard_found().await?;
                // Before the typing lock, never while holding it.
                let Ok(permit) = permits.clone().acquire_owned().await else {
                    return refuse("no turn to start it");
                };
                let Some(_typing) = self.typing_lock().await else {
                    return refuse("another program is typing into a pane; nothing was sent");
                };
                // A doorbell may have started a turn meanwhile.
                if resting(&self.restart_agent(pane).await?) {
                    let Some(busy) = self.busy_guard(format!("restart of {agent}")) else {
                        return Err(Stop::Later);
                    };
                    // Right before `/exit`, not as it was at the scan.
                    let start = self.right_proof(agent, pane).await?;
                    self.restart_screen(pane, &kind).await?;
                    let Some(shell) = self.shell_pid(pane).await else {
                        return refuse("herdr does not say which shell its pane has");
                    };
                    if let Err(e) = crate::lean::refresh_settings(&start.settings) {
                        eprintln!("agent-fleet host: restart of {agent}: settings: {e:#}");
                    }
                    let mut plan = start.plan();
                    plan.args.extend(more);
                    self.restart_exit(id, agent, pane, &plan).await?;
                    break (start, plan, shell, busy, permit);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return refuse("it has not come to rest");
            }
            tokio::time::sleep(WAITS.poll).await;
        };
        let left = self.restart_left(pane).await;
        // Its one refusal is claude's exit dialog: the work behind it may run for long, and each
        // try types `/exit` into the pane.
        if matches!(left, Err(Stop::Refuse(_))) {
            let until = Utc::now() + AFTER_DIALOG;
            self.right_move(agent, &Step::Busy(id.into(), until));
        }
        left?;
        self.restart_move(id, Move::Left);
        // Nothing is typed unless the same shell is in front with no child of it.
        let deadline = tokio::time::Instant::now() + WAITS.shell;
        while shell_alone(&self.cfg.mux, pane).await != Some(true)
            || self.shell_pid(pane).await != Some(shell)
        {
            if tokio::time::Instant::now() >= deadline {
                let why = "no shell was left after /exit: nothing was typed";
                return Err(Stop::Fail(why.into()));
            }
            tokio::time::sleep(WAITS.poll).await;
        }
        if start.coordinator {
            // The old one has left its pane: the reason is what somebody acts on.
            match may_start_coordinator(&self.cfg.data_dir) {
                MayStart::Yes => {}
                MayStart::No => {
                    return Err(Stop::Fail(
                        "the coordinator's seat moved: not started".into(),
                    ));
                }
                MayStart::Unreadable(why) | MayStart::Unproved(why) => {
                    return Err(Stop::Fail(why));
                }
            }
        }
        self.restart_move(id, Move::Start);
        self.right_shell(agent, pane, &start).await?;
        self.right_start(agent, pane, &plan, &mut || true)
            .await
            .map_err(Stop::Fail)?;
        self.restart_move(id, Move::Started);
        self.restart_prove(agent, pane, &plan).await?;
        self.program_started(agent);
        self.record_restart(agent, pane).await;
        Ok(())
    }

    /// The pane's shell set up as at a spawn: the shell a multiplexer restores has none of it.
    async fn right_shell(&self, agent: &str, pane: &str, start: &Start) -> Result<(), Stop> {
        let (mux, name) = (&self.cfg.mux, short(agent));
        let fail = |e: anyhow::Error| Stop::Fail(format!("its shell was not set up: {e:#}"));
        pane_ready(mux, pane, name).await.map_err(fail)?;
        if self.cfg.lower
            && let Err(e) = lower(mux, pane, name).await
        {
            eprintln!("agent-fleet host: restart of {agent}: lower class: {e:#}");
        }
        profile_env(
            mux,
            pane,
            name,
            ProfileEnv {
                name: &start.profile,
                unset_env: &start.unset_env,
                env: &start.env,
                env_file: &start.env_file,
            },
            home(),
        )
        .await
        .map_err(fail)?;
        // Best effort, as at a spawn: each costs isolation or disk, not the start.
        let scratch = start.scratch.as_deref().map(crate::tmpdir::export_line);
        let cargo = cargo_debuginfo_line(
            Path::new(&start.cwd),
            crate::platform::FACTS.unpacked_debuginfo,
            std::env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .or_else(|| crate::tmpdir::home().map(|h| h.join(".cargo")))
                .as_deref(),
        );
        for (what, line) in [("TMPDIR export", scratch), ("cargo export", cargo)] {
            if let Some(line) = line
                && let Err(e) = pane_run_confirmed(mux, pane, name, what, &line, "").await
            {
                eprintln!("agent-fleet host: restart of {agent}: {what}: {e:#}");
            }
        }
        let program = Program::of(&start.kind);
        if let Err(e) = goes_first(mux, pane, name, program, &self.cfg.data_dir).await {
            eprintln!("agent-fleet host: restart of {agent}: out-of-memory order: {e:#}");
        }
        pane_interrupt(mux, pane, name).await.map_err(fail)
    }

    /// Up to [`TRIES`] starts, each only into a shell that answers. `again` is asked right before
    /// the line of each try after the first; `false` types no more.
    async fn right_start(
        &self,
        agent: &str,
        pane: &str,
        plan: &Plan,
        again: &mut (dyn FnMut() -> bool + Send),
    ) -> Result<(), String> {
        let mux = &self.cfg.mux;
        let mut why = String::new();
        for n in 0..TRIES {
            if n > 0 {
                // Never typed into a program that runs.
                if shell_alone(mux, pane).await != Some(true) {
                    return Ok(());
                }
                pane_interrupt(mux, pane, short(agent))
                    .await
                    .map_err(|e| format!("the resume did not start: {e:#}"))?;
                // The try before took a while: what may be typed now is asked anew.
                if !again() {
                    return Err(format!("its line is not typed again: {why}"));
                }
            }
            match self.restart_typed(agent, pane, plan).await {
                Ok(()) if !program_missing(mux, pane).await => return Ok(()),
                Ok(()) => why = crate::pane_shell::not_started(mux, pane).await,
                Err(e) => why = e,
            }
        }
        Err(format!("{TRIES} starts failed: {why}"))
    }
}
